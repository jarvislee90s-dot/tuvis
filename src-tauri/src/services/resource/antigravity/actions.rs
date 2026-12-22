//! Antigravity Skill 资源动作（R01–R07 / R3）：导入仓库、分配/迁移作用域、
//! 显式同步、撤销、仓库更新同步、工具启停状态与部署回读。
//!
//! 前端只提交发现 ID/仓库 ID、revision 和 scope；所有真实路径由后端解析。
//! macOS 与 Windows 均已开放事件触发式受管整包复制写入；未开放平台在任何写入之前拒绝。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{deploy, package, Scope};
use crate::database::dao::antigravity as dao;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Action {
    Import {
        id: String,
    },
    Assign {
        id: String,
        revision: String,
        scope: Scope,
    },
    Sync {
        id: String,
        revision: String,
    },
    Disable {
        id: String,
        revision: String,
    },
}

/// 结构化同步结果：禁止只写日志而界面仍显示正常受管。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncIssue {
    pub extension_id: String,
    pub code: String,
    pub message: String,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub synced: Vec<String>,
    pub issues: Vec<SyncIssue>,
    #[serde(default)]
    pub cleanup_warnings: Vec<super::deploy::CleanupWarning>,
}

fn push_cleanup_warning(
    report: &mut SyncReport,
    extension_id: &str,
    operation: &str,
    msg: String,
    detail: Option<super::deploy::CleanupWarning>,
) {
    let structured = detail.unwrap_or_else(|| {
        super::deploy::cleanup_warning_from_legacy_text(
            extension_id,
            operation,
            std::path::Path::new(""),
            &msg,
            true,
        )
    });
    report.cleanup_warnings.push(structured);
    report.issues.push(SyncIssue {
        extension_id: extension_id.to_string(),
        code: "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE".into(),
        message: msg,
        state: "cleanup_residue".into(),
    });
}

fn action_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 所有会修改 Antigravity 仓库/受管副本/工具启停/预设批次的入口共享此互斥锁。
/// 锁顺序统一为「资源变更锁 → 数据库锁」，避免与外部持 DB 锁路径形成环形等待。
pub(crate) fn lock_skill_mutations() -> std::sync::MutexGuard<'static, ()> {
    action_lock().lock().unwrap_or_else(|e| e.into_inner())
}

/// 统一 revision 构造：来源 + 源摘要 + 部署版本（非空不透明字符串）。
pub fn revision_for(extension_id: &str, source_digest: &str, deployed_rev: i64) -> String {
    super::stable_id(
        "agrev",
        &format!("{extension_id}:{source_digest}:{deployed_rev}"),
    )
}

fn revision_for_generation(
    extension_id: &str,
    source_digest: &str,
    deployed_rev: i64,
    generation: i64,
) -> String {
    if generation == 0 {
        revision_for(extension_id, source_digest, deployed_rev)
    } else {
        super::stable_id(
            "agrev",
            &format!("{extension_id}:{source_digest}:{deployed_rev}:g{generation}"),
        )
    }
}

pub(crate) fn home_skills(home: &Path) -> PathBuf {
    home.join(".tuvis").join("skills")
}

fn extension_name(id: &str) -> Result<&str, String> {
    id.strip_prefix("skill-")
        .filter(|n| !n.is_empty() && !n.contains(['/', '\\', '\0']) && !n.contains(".."))
        .ok_or_else(|| format!("ANTIGRAVITY_INVALID_REPO_ID: bad repo id (skill-<name>): {id}"))
}

pub(crate) fn source_digest_of_repo(home: &Path, name: &str) -> Result<String, String> {
    let path = home_skills(home).join(name);
    if !path.is_dir() || path.is_symlink() {
        return Err(format!(
            "ANTIGRAVITY_REPO_SKILL_MISSING: repo skill missing or not plain directory: {name}"
        ));
    }
    package::digest_package(&path)
}

fn current_revision(
    conn: &Connection,
    extension_id: &str,
    source_digest: &str,
) -> Result<String, String> {
    let rev = dao::get_deployment_conn(conn, extension_id)
        .map_err(|e| e.to_string())?
        .map(|d| d.revision)
        .unwrap_or(0);
    let gen = dao::get_generation_conn(conn, extension_id).map_err(|e| e.to_string())?;
    Ok(revision_for_generation(
        extension_id,
        source_digest,
        rev,
        gen,
    ))
}

fn ensure_revision(
    conn: &Connection,
    extension_id: &str,
    source_digest: &str,
    provided: &str,
) -> Result<(), String> {
    if provided.trim().is_empty() {
        return Err("ANTIGRAVITY_REVISION_REQUIRED: revision is empty".into());
    }
    let now = current_revision(conn, extension_id, source_digest)?;
    if provided != now {
        return Err(format!(
            "ANTIGRAVITY_REVISION_STALE: stale revision (current {now}); refresh and retry"
        ));
    }
    Ok(())
}

fn target_digest(path: &Path) -> Result<Option<String>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: target stat failed: {e}"
        )),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("ANTIGRAVITY_DEPLOY_INVALID: target link or non-dir".into());
            }
            package::digest_package(path)
                .map(Some)
                .map_err(|_| "ANTIGRAVITY_DEPLOY_CONFLICT: target digest unreadable".to_string())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceDigest<'a> {
    Present(&'a str),
    Missing,
    Unreadable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DeployState {
    pub external_modified: bool,
    pub pending_sync: bool,
    pub deploy_missing: bool,
    pub source_missing: bool,
    pub source_unreadable: bool,
    pub conflict: bool,
    pub identity_unverified: bool,
    pub reload_required: bool,
}

fn identity_conflict_message(state: &DeployState, suffix: &str) -> String {
    if state.identity_unverified {
        format!("target ownership identity cannot be verified; {suffix}")
    } else {
        format!("source and target both changed; {suffix}")
    }
}

/// R3 状态判定：以最后一次成功部署记录（source_digest/deployed_digest）为基准，
/// 同时比较源目录当前状态与目标目录当前摘要。
pub(crate) fn deployment_state(
    conn: &Connection,
    _home: &Path,
    rec: &dao::DeploymentRecord,
    current_source: SourceDigest<'_>,
) -> DeployState {
    let (source_changed, source_missing, source_unreadable) = match current_source {
        SourceDigest::Present(d) => (d != rec.source_digest, false, false),
        SourceDigest::Missing => (false, true, false),
        SourceDigest::Unreadable => (false, false, true),
    };
    let target = PathBuf::from(&rec.target_key);
    let mut st = match target_digest(&target) {
        Err(_) => DeployState {
            external_modified: true,
            pending_sync: source_changed,
            deploy_missing: false,
            source_missing,
            source_unreadable,
            conflict: true,
            identity_unverified: false,
            reload_required: false,
        },
        Ok(None) => DeployState {
            external_modified: false,
            pending_sync: source_changed,
            deploy_missing: true,
            source_missing,
            source_unreadable,
            conflict: false,
            identity_unverified: false,
            reload_required: false,
        },
        Ok(Some(actual)) => {
            // 归属校验 fail-closed：身份记录缺失/旧格式/读取失败/当前目录身份不符均不可视为健康。
            let identity_verified = dao::get_deployment_identity_conn(conn, &rec.extension_id)
                .ok()
                .flatten()
                .filter(|id| deploy::identity_format_valid(id))
                .and_then(|id| deploy::target_fs_identity(&target).map(|current| current == id));
            let identity_unverified = identity_verified != Some(true);
            let target_changed = actual != rec.deployed_digest || identity_unverified;
            DeployState {
                external_modified: target_changed,
                pending_sync: source_changed,
                deploy_missing: false,
                source_missing,
                source_unreadable,
                conflict: identity_unverified || (target_changed && source_changed),
                identity_unverified,
                reload_required: !target_changed
                    && !source_changed
                    && !source_missing
                    && !source_unreadable,
            }
        }
    };
    if source_missing || source_unreadable {
        st.reload_required = false;
    }
    st
}

/// 读取仓库来源当前摘要并分类（供状态/同步/扫描共用）。
pub(crate) fn repo_source_state(home: &Path, name: &str) -> Result<String, &'static str> {
    let path = home_skills(home).join(name);
    if !path.exists() || path.is_symlink() || !path.is_dir() {
        return Err("missing");
    }
    package::digest_package(&path).map_err(|_| "unreadable")
}

fn issue_from_error(ext_id: &str, err: &str, state: &str) -> SyncIssue {
    let code = err
        .split(':')
        .next()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or("ANTIGRAVITY_DEPLOY_CONFLICT")
        .trim()
        .to_string();
    SyncIssue {
        extension_id: ext_id.to_string(),
        code,
        message: err.to_string(),
        state: state.to_string(),
    }
}

fn register_repo_extension(
    conn: &Connection,
    ext_id: &str,
    name: &str,
    dest: &Path,
) -> Result<(), String> {
    let now = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT OR IGNORE INTO extensions
         (id, kind, name, description, source_path, source_url, version, tags, suite, source_tool, is_native, installed_at, updated_at)
         VALUES (?1, 'skill', ?2, NULL, ?3, NULL, NULL, 'antigravity', NULL, 'antigravity', 0, ?4, ?4)",
        rusqlite::params![ext_id, name, dest.to_string_lossy(), now],
    )
    .map_err(|e| format!("ANTIGRAVITY_REPO_REGISTER_FAIL: extension insert failed: {e}"))?;
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT kind, name FROM extensions WHERE id = ?1",
            [ext_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("ANTIGRAVITY_REPO_REGISTER_FAIL: extension readback failed: {e}"))?;
    match row {
        Some((kind, existing_name)) if kind == "skill" && existing_name == name => Ok(()),
        Some(_) => Err(format!(
            "ANTIGRAVITY_REPO_NAME_TAKEN: extension registry conflict for {ext_id}"
        )),
        None => Err(format!(
            "ANTIGRAVITY_REPO_REGISTER_FAIL: extension record missing after register: {ext_id}"
        )),
    }
}

/// 导入发现来源到 Tuvis 仓库（不改变原生入口）。
fn import_discovery_to_repo(
    home: &Path,
    conn: &Connection,
    discovery_id: &str,
) -> Result<String, String> {
    let sources = super::discovery::discover(home, None)?;
    let mut found: Option<(super::Source, super::EntryRef)> = None;
    for source in sources {
        if source.id == discovery_id {
            if let Some(origin) = source.origins.first() {
                found = Some((source.clone(), origin.clone()));
            }
            break;
        }
        if let Some(origin) = source
            .origins
            .iter()
            .find(|o| o.id == discovery_id)
            .cloned()
        {
            found = Some((source.clone(), origin));
            break;
        }
    }
    if found.is_none() {
        // 按后端已登记项目对象重新解析来源，不依赖全局单份缓存，避免多视图/切换互相覆盖。
        if let Ok(projects) = dao::list_projects_conn(conn) {
            for project in projects {
                let path = PathBuf::from(&project.path);
                if !path.is_dir() || path.is_symlink() {
                    continue;
                }
                if let Ok(project_sources) = super::discovery::discover(home, Some(&path)) {
                    for source in project_sources {
                        if source.id == discovery_id {
                            if let Some(origin) = source.origins.first() {
                                found = Some((source.clone(), origin.clone()));
                            }
                            break;
                        }
                        if let Some(origin) = source
                            .origins
                            .iter()
                            .find(|o| o.id == discovery_id)
                            .cloned()
                        {
                            found = Some((source.clone(), origin));
                            break;
                        }
                    }
                }
                if found.is_some() {
                    break;
                }
            }
        }
    }
    let Some((source, origin)) = found else {
        return Err(format!(
            "ANTIGRAVITY_ENTRY_NOT_FOUND: entry missing: {discovery_id}"
        ));
    };
    if source.kind != "skill" {
        return Err(format!(
            "ANTIGRAVITY_NOT_SKILL: only skill entries supported: {discovery_id}"
        ));
    }
    let src = PathBuf::from(&origin.path);
    if !src.is_dir() || src.is_symlink() {
        return Err("ANTIGRAVITY_ENTRY_UNSAFE: entry is link or missing, refusing import".into());
    }
    let digest = package::digest_package(&src)?;
    let name = if source
        .name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        source.name.clone()
    } else {
        super::fs_token("skill", &format!("{}:{}", source.name, digest))
    };
    let dest = home_skills(home).join(&name);
    let ext_id = format!("skill-{name}");
    if dest.exists() {
        let existing = package::digest_package(&dest)?;
        if existing == digest {
            register_repo_extension(conn, &ext_id, &name, &dest)?;
            return Ok(ext_id);
        }
        return Err(format!(
            "ANTIGRAVITY_REPO_NAME_TAKEN: repo has same-name different skill: {name}"
        ));
    }
    std::fs::create_dir_all(home_skills(home))
        .map_err(|e| format!("ANTIGRAVITY_REPO_MKDIR: repo mkdir failed: {e}"))?;
    package::copy_package(&src, &dest)?;
    register_repo_extension(conn, &ext_id, &name, &dest)?;
    Ok(ext_id)
}

pub(crate) fn deploy_assign_outcome(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
    source_digest: &str,
) -> Result<deploy::DeployOutcome, String> {
    let existing = dao::get_deployment_conn(conn, extension_id).map_err(|e| e.to_string())?;
    if let Some(rec) = &existing {
        if rec.scope != scope.as_str() {
            return deploy::migrate_skill_engine_expected_with_warning(
                home,
                conn,
                extension_id,
                name,
                scope,
                source,
                source_digest,
            )
            .map_err(|e| e.to_string());
        }
    }
    deploy::deploy_skill_engine_expected_with_warning(
        home,
        conn,
        extension_id,
        name,
        scope,
        source,
        source_digest,
    )
    .map_err(|e| e.to_string())
}

pub(crate) fn deploy_assign(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
    source: &Path,
    source_digest: &str,
) -> Result<Option<String>, String> {
    deploy_assign_outcome(home, conn, extension_id, name, scope, source, source_digest)
        .map(|o| o.cleanup_warning)
}

pub fn apply_repo_skill(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
    name: &str,
    scope: Scope,
) -> Result<(), String> {
    let repo = home_skills(home).join(name);
    let digest = source_digest_of_repo(home, name)?;
    deploy_assign(home, conn, extension_id, name, scope, &repo, &digest).map(|_| ())
}

/// 核心动作执行（注入 home/conn，便于隔离测试）。
pub fn execute_action(
    home: &Path,
    conn: &Connection,
    action: &Action,
) -> Result<SyncReport, String> {
    execute_action_engine(home, conn, action, true)
}

pub fn execute_action_engine(
    home: &Path,
    conn: &Connection,
    action: &Action,
    enforce_write_gate: bool,
) -> Result<SyncReport, String> {
    let _guard = lock_skill_mutations();
    execute_action_engine_locked(home, conn, action, enforce_write_gate)
}

fn execute_action_engine_locked(
    home: &Path,
    conn: &Connection,
    action: &Action,
    enforce_write_gate: bool,
) -> Result<SyncReport, String> {
    let res = execute_action_engine_core(home, conn, action, enforce_write_gate);
    if let Ok(ref report) = res {
        if !report.cleanup_warnings.is_empty() {
            let _ = dao::record_cleanup_warnings_conn(conn, &report.cleanup_warnings);
        }
    }
    res
}

fn execute_action_engine_core(
    home: &Path,
    conn: &Connection,
    action: &Action,
    enforce_write_gate: bool,
) -> Result<SyncReport, String> {
    if enforce_write_gate && !super::skill_write_enabled() {
        return Err("ANTIGRAVITY_SKILL_WRITE_DISABLED: platform skill write closed".into());
    }
    if enforce_write_gate
        && !crate::database::dao::agent_tool::get_tool_enabled_checked_conn(conn, "antigravity")?
    {
        return Err("W5_TOOL_DISABLED:antigravity".into());
    }
    if super::preset::unfinished_preset_has_skill(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?
    {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset rollback requires recovery first; zero writes"
                .into(),
        );
    }
    toggle_job_guard(conn)?;
    let mut report = SyncReport::default();
    match action {
        Action::Import { id } => {
            let ext_id = import_discovery_to_repo(home, conn, id)?;
            let ids: std::collections::BTreeSet<String> = std::iter::once(ext_id).collect();
            report = sync_assigned_after_repo_update_engine_filtered(
                home,
                conn,
                enforce_write_gate,
                Some(&ids),
                false,
            );
        }
        Action::Assign {
            id,
            revision,
            scope,
        } => {
            let name = extension_name(id)?;
            let repo = home_skills(home).join(name);
            let digest = source_digest_of_repo(home, name)?;
            ensure_revision(conn, id, &digest, revision)?;
            let outcome = deploy_assign_outcome(home, conn, id, name, *scope, &repo, &digest)?;
            if let Some(warn) = outcome.cleanup_warning {
                push_cleanup_warning(
                    &mut report,
                    id,
                    "assign",
                    warn,
                    outcome.cleanup_warning_detail,
                );
            }
            report.synced.push(id.clone());
        }
        Action::Sync { id, revision } => {
            let name = extension_name(id)?;
            let rec = dao::get_deployment_conn(conn, id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "ANTIGRAVITY_NOT_ASSIGNED: not assigned, cannot sync".to_string())?;
            let repo = home_skills(home).join(name);
            let digest = source_digest_of_repo(home, name)?;
            ensure_revision(conn, id, &digest, revision)?;
            let scope = match rec.scope.as_str() {
                "shared" => Scope::Shared,
                "cliOnly" => Scope::CliOnly,
                other => {
                    return Err(format!(
                        "ANTIGRAVITY_BAD_DEPLOY_SCOPE: bad deploy scope: {other}"
                    ))
                }
            };
            let state = deployment_state(conn, home, &rec, SourceDigest::Present(&digest));
            if state.conflict {
                report.issues.push(SyncIssue {
                    extension_id: id.clone(),
                    code: "ANTIGRAVITY_DEPLOY_CONFLICT".into(),
                    message: identity_conflict_message(&state, "preserving target"),
                    state: "conflict".into(),
                });
                return Ok(report);
            }
            if state.external_modified {
                report.issues.push(SyncIssue {
                    extension_id: id.clone(),
                    code: "ANTIGRAVITY_DEPLOY_CONFLICT".into(),
                    message: "target externally modified; preserving state".into(),
                    state: "external_modified".into(),
                });
                return Ok(report);
            }
            if !state.deploy_missing && rec.source_digest == digest && !state.pending_sync {
                report.synced.push(id.clone());
                return Ok(report);
            }
            let deploy_res = if state.deploy_missing {
                deploy::redeploy_missing_engine_expected_with_warning(
                    home, conn, id, name, scope, &repo, &digest,
                )
                .map_err(|e| e.to_string())
            } else {
                deploy_assign_outcome(home, conn, id, name, scope, &repo, &digest)
            };
            match deploy_res {
                Ok(outcome) => {
                    if let Some(warn) = outcome.cleanup_warning {
                        push_cleanup_warning(
                            &mut report,
                            id,
                            "sync",
                            warn,
                            outcome.cleanup_warning_detail,
                        );
                    }
                    report.synced.push(id.clone());
                }
                Err(e) => {
                    let post = dao::get_deployment_conn(conn, id)
                        .ok()
                        .flatten()
                        .map(|r| deployment_state(conn, home, &r, SourceDigest::Present(&digest)));
                    let st = match post {
                        Some(s) if s.external_modified => "external_modified",
                        Some(s) if s.pending_sync => "pending_sync",
                        _ => "error",
                    };
                    report.issues.push(issue_from_error(id, &e, st));
                    return Ok(report);
                }
            }
        }
        Action::Disable { id, revision } => {
            let name = extension_name(id)?;
            let Some(rec) = dao::get_deployment_conn(conn, id).map_err(|e| e.to_string())? else {
                let _ = repo_source_state(home, name);
                #[cfg(test)]
                run_after_disable_repo_state_hook(home, name);
                return Err(format!(
                    "ANTIGRAVITY_REVISION_STALE: skill {name} is not deployed; refresh and retry"
                ));
            };
            let repo_state = repo_source_state(home, name);
            #[cfg(test)]
            run_after_disable_repo_state_hook(home, name);
            let digest = match repo_state {
                Ok(d) => d,
                Err(_) => rec.source_digest.clone(),
            };
            ensure_revision(conn, id, &digest, revision)?;
            let (maybe_warn, detail) = deploy::undeploy_skill_with_warning_detail(home, conn, id)
                .map_err(|e| e.to_string())?;
            if let Some(warn) = maybe_warn {
                push_cleanup_warning(&mut report, id, "disable", warn, detail);
            }
            report.synced.push(id.clone());
        }
    }
    Ok(report)
}

/// 仓库内更新后触发已分配项同步；冲突/失败结构化返回（不覆盖外部内容）。
/// `only_ids` 限定本次实际更新的技能；`check_only` 只报告差异、不写入受管副本。
pub(crate) fn sync_assigned_after_repo_update_engine_filtered(
    home: &Path,
    conn: &Connection,
    enforce_write_gate: bool,
    only_ids: Option<&std::collections::BTreeSet<String>>,
    check_only: bool,
) -> SyncReport {
    let mut report = SyncReport::default();
    if enforce_write_gate {
        if !super::skill_write_enabled() {
            return report;
        }
        match crate::database::dao::agent_tool::get_tool_enabled_checked_conn(conn, "antigravity") {
            Ok(true) => {}
            Ok(false) => return report,
            Err(e) => {
                report.issues.push(SyncIssue {
                    extension_id: String::new(),
                    code: "ANTIGRAVITY_TOOL_STATE_READ_FAIL".into(),
                    message: e,
                    state: "error".into(),
                });
                return report;
            }
        }
    }
    match super::preset::unfinished_preset_has_skill(conn) {
        Ok(true) => {
            report.issues.push(SyncIssue {
                extension_id: String::new(),
                code: "ANTIGRAVITY_PRESET_RECOVERY_PENDING".into(),
                message: "unfinished preset rollback requires recovery; zero sync writes".into(),
                state: "recovery_pending".into(),
            });
            return report;
        }
        Ok(false) => {}
        Err(e) => {
            report.issues.push(SyncIssue {
                extension_id: String::new(),
                code: "ANTIGRAVITY_DATABASE_READ_FAIL".into(),
                message: e,
                state: "error".into(),
            });
            return report;
        }
    }
    match dao::get_toggle_job_conn(conn) {
        Ok(Some(_)) => {
            report.issues.push(SyncIssue {
                extension_id: String::new(),
                code: "ANTIGRAVITY_TOOL_TOGGLE_PENDING".into(),
                message: "unfinished tool toggle requires recovery; zero sync writes".into(),
                state: "recovery_pending".into(),
            });
            return report;
        }
        Ok(None) => {}
        Err(e) => {
            report.issues.push(SyncIssue {
                extension_id: String::new(),
                code: "ANTIGRAVITY_DATABASE_READ_FAIL".into(),
                message: e.to_string(),
                state: "error".into(),
            });
            return report;
        }
    }
    let deps = match dao::list_deployments_conn(conn) {
        Ok(d) => d,
        Err(e) => {
            report.issues.push(SyncIssue {
                extension_id: String::new(),
                code: "ANTIGRAVITY_DATABASE_READ_FAIL".into(),
                message: e.to_string(),
                state: "error".into(),
            });
            return report;
        }
    };
    for d in deps {
        if let Some(ids) = only_ids {
            if !ids.contains(&d.extension_id) {
                continue;
            }
        }
        let Some(name) = d.extension_id.strip_prefix("skill-") else {
            continue;
        };
        let repo = home_skills(home).join(name);
        let digest = match repo_source_state(home, name) {
            Ok(dig) => dig,
            Err(kind) => {
                let (code, state) = if kind == "missing" {
                    ("ANTIGRAVITY_REPO_SKILL_MISSING", "source_missing")
                } else {
                    ("ANTIGRAVITY_REPO_SKILL_UNREADABLE", "source_unreadable")
                };
                report.issues.push(SyncIssue {
                    extension_id: d.extension_id.clone(),
                    code: code.into(),
                    message: if kind == "missing" {
                        "repo source missing; target preserved".into()
                    } else {
                        "repo source unreadable; target preserved".into()
                    },
                    state: state.into(),
                });
                continue;
            }
        };
        let scope = match d.scope.as_str() {
            "shared" => Scope::Shared,
            "cliOnly" => Scope::CliOnly,
            _ => continue,
        };
        let state = deployment_state(conn, home, &d, SourceDigest::Present(&digest));
        if check_only {
            if state.conflict {
                report.issues.push(SyncIssue {
                    extension_id: d.extension_id.clone(),
                    code: "ANTIGRAVITY_DEPLOY_CONFLICT".into(),
                    message: identity_conflict_message(&state, "preserving target"),
                    state: "conflict".into(),
                });
            } else if state.external_modified {
                report.issues.push(SyncIssue {
                    extension_id: d.extension_id.clone(),
                    code: "ANTIGRAVITY_DEPLOY_CONFLICT".into(),
                    message: "target externally modified; preserving".into(),
                    state: "external_modified".into(),
                });
            } else if state.deploy_missing {
                report.issues.push(SyncIssue {
                    extension_id: d.extension_id.clone(),
                    code: "ANTIGRAVITY_DEPLOY_MISSING".into(),
                    message: "target missing; check only, no auto rebuild".into(),
                    state: "deploy_missing".into(),
                });
            } else if state.pending_sync {
                report.issues.push(SyncIssue {
                    extension_id: d.extension_id.clone(),
                    code: "ANTIGRAVITY_DEPLOY_SYNC".into(),
                    message: "repo updated; managed target not synced".into(),
                    state: "pending_sync".into(),
                });
            }
            continue;
        }
        if digest == d.source_digest {
            continue;
        }
        if state.conflict {
            report.issues.push(SyncIssue {
                extension_id: d.extension_id.clone(),
                code: "ANTIGRAVITY_DEPLOY_CONFLICT".into(),
                message: identity_conflict_message(&state, "preserving target"),
                state: "conflict".into(),
            });
            continue;
        }
        if state.external_modified {
            report.issues.push(SyncIssue {
                extension_id: d.extension_id.clone(),
                code: "ANTIGRAVITY_DEPLOY_CONFLICT".into(),
                message: "target externally modified; pending repo update not applied".into(),
                state: "external_modified".into(),
            });
            continue;
        }
        if state.deploy_missing {
            report.issues.push(SyncIssue {
                extension_id: d.extension_id.clone(),
                code: "ANTIGRAVITY_DEPLOY_MISSING".into(),
                message: "target missing; repo update not auto-rebuilt".into(),
                state: "deploy_missing".into(),
            });
            continue;
        }
        match deploy_assign_outcome(home, conn, &d.extension_id, name, scope, &repo, &digest) {
            Ok(outcome) => {
                if let Some(warn) = outcome.cleanup_warning {
                    push_cleanup_warning(
                        &mut report,
                        &d.extension_id,
                        "sync",
                        warn,
                        outcome.cleanup_warning_detail,
                    );
                }
                report.synced.push(d.extension_id);
            }
            Err(e) => {
                let post = dao::get_deployment_conn(conn, &d.extension_id)
                    .ok()
                    .flatten()
                    .map(|r| deployment_state(conn, home, &r, SourceDigest::Present(&digest)));
                let state = match post {
                    Some(s) if s.external_modified => "external_modified",
                    Some(s) if s.pending_sync => "pending_sync",
                    _ => "error",
                };
                report
                    .issues
                    .push(issue_from_error(&d.extension_id, &e, state));
            }
        }
    }
    report
}

pub fn sync_assigned_after_repo_update(home: &Path, conn: &Connection) -> SyncReport {
    sync_assigned_after_repo_update_engine(home, conn, true)
}

pub fn sync_assigned_after_repo_update_engine(
    home: &Path,
    conn: &Connection,
    enforce_write_gate: bool,
) -> SyncReport {
    sync_assigned_after_repo_update_engine_filtered(home, conn, enforce_write_gate, None, false)
}

/// 仅同步本次确实更新的仓库技能 ID，避免无关节外同步其他待同步项。
pub fn sync_assigned_for_skill_ids(
    home: &Path,
    conn: &Connection,
    ids: &std::collections::BTreeSet<String>,
) -> SyncReport {
    sync_assigned_after_repo_update_engine_filtered(home, conn, true, Some(ids), false)
}

/// 纯扫描差异报告：不写入任何受管副本。
pub fn check_assigned_deployments(home: &Path, conn: &Connection) -> SyncReport {
    sync_assigned_after_repo_update_engine_filtered(home, conn, true, None, true)
}

fn assignment_snapshot(conn: &Connection, ext_id: &str) -> Result<(bool, String), String> {
    conn.query_row(
        "SELECT enabled, link_status FROM extension_assignments
         WHERE extension_id = ?1 AND agent_tool_id = 'antigravity'
         ORDER BY (sub_agent_id IS NOT NULL) LIMIT 1",
        [ext_id],
        |row| Ok((row.get::<_, i64>(0)? != 0, row.get::<_, String>(1)?)),
    )
    .map_err(|e| format!("assignment snapshot read failed: {e}; preserving"))
}

fn disable_backup_dir(home: &Path) -> PathBuf {
    deploy::work_root(home)
        .join("tool-disabled")
        .join(run_token("disabled"))
}

fn run_token(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    super::fs_token(prefix, &format!("{nanos}:{}", std::process::id()))
}

fn cleanup_owned_dir(home: &Path, dir: &Path) -> Option<String> {
    let base = deploy::work_root(home).join("tool-disabled");
    if dir.starts_with(&base) && deploy::managed_work_path(home, dir) {
        // 仅尝试删除空目录；非空表示存在未确认归属/需保留对象，保留并报告路径。
        if let Err(e) = std::fs::remove_dir(dir) {
            if e.kind() != std::io::ErrorKind::NotFound
                && e.kind() != std::io::ErrorKind::DirectoryNotEmpty
            {
                return Some(format!(
                    "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}: {e}",
                    dir.display()
                ));
            }
            if e.kind() == std::io::ErrorKind::DirectoryNotEmpty {
                return Some(format!(
                    "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}: directory not empty; preserved",
                    dir.display()
                ));
            }
        }
    }
    None
}

fn source_for_disabled(home: &Path, r: &dao::DisabledDeploymentRecord) -> Result<PathBuf, String> {
    if let Some(bp) = r.backup_path.as_deref() {
        let p = Path::new(bp);
        if deploy::managed_work_path(home, p)
            && p.is_dir()
            && package::digest_package(p).ok().as_deref() == Some(r.deployed_digest.as_str())
        {
            return Ok(p.to_path_buf());
        }
        return Err(
            "ANTIGRAVITY_DEPLOY_CONFLICT: disabled backup missing or digest mismatch; preserving"
                .into(),
        );
    }
    // 无备份：原目标在禁用前已缺失；只有仓库内容与原部署摘要一致才可恢复。
    let name = r.extension_id.strip_prefix("skill-").ok_or_else(|| {
        format!(
            "ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}",
            r.extension_id
        )
    })?;
    let repo = home_skills(home).join(name);
    if package::digest_package(&repo).ok().as_deref() == Some(r.deployed_digest.as_str()) {
        return Ok(repo);
    }
    Err("ANTIGRAVITY_REPO_SKILL_MISSING: source for disabled deployment unavailable or version mismatch".into())
}

fn restore_assignment_snapshot(
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
) -> Result<(), String> {
    let updated = conn
        .execute(
            "UPDATE extension_assignments
             SET enabled = ?2, link_status = ?3
             WHERE extension_id = ?1 AND agent_tool_id = 'antigravity'",
            rusqlite::params![
                r.extension_id,
                r.assignment_enabled as i64,
                r.assignment_link_status
            ],
        )
        .map_err(|e| format!("assignment restore failed: {e}"))?;
    if updated != 1 {
        return Err("restored assignment row missing; snapshot preserved".into());
    }
    Ok(())
}

fn cleanup_disabled_backups(home: &Path, records: &[dao::DisabledDeploymentRecord]) -> Vec<String> {
    let mut parents: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
    let mut errors = Vec::new();
    for r in records {
        let Some(bp) = r.backup_path.as_deref() else {
            continue;
        };
        let p = Path::new(bp);
        if let Some(parent) = p.parent() {
            parents.insert(parent.to_path_buf());
        }
        if !deploy::managed_work_path(home, p) || p.is_symlink() {
            if p.exists() {
                errors.push(format!(
                    "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}: backup path unsafe; preserved",
                    p.display()
                ));
            }
            continue;
        }
        if !p.exists() {
            continue;
        }
        if !p.is_dir()
            || package::digest_package(p).ok().as_deref() != Some(r.deployed_digest.as_str())
        {
            errors.push(format!(
                "{}: ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: backup changed; preserved at {}",
                r.extension_id,
                p.display()
            ));
            continue;
        }
        if let Err(e) = std::fs::remove_dir_all(p) {
            if e.kind() != std::io::ErrorKind::NotFound {
                errors.push(format!(
                    "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}: {e}",
                    p.display()
                ));
            }
        }
    }
    for dir in parents {
        if let Some(e) = cleanup_owned_dir(home, &dir) {
            errors.push(e);
        }
    }
    errors
}

fn verify_disabled_final_states(
    home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
) -> Result<(), String> {
    for r in records {
        let cur = dao::get_deployment_conn(conn, &r.extension_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored deployment missing before toggle commit; preserved",
                    r.extension_id
                )
            })?;
        let actual = target_digest(Path::new(&r.target_key))?;
        let (enabled, status) = assignment_snapshot(conn, &r.extension_id)?;
        if cur.scope != r.scope
            || cur.target_key != r.target_key
            || cur.deployed_digest != r.deployed_digest
            || actual.as_deref() != Some(r.deployed_digest.as_str())
            || enabled != r.assignment_enabled
            || status != r.assignment_link_status
        {
            return Err(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored state mismatch before toggle commit; snapshot preserved",
                r.extension_id
            ));
        }
        verify_enable_action_applied(home, conn, r)?;
    }
    Ok(())
}

fn verify_disabled_removed_states(
    _home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
) -> Result<(), String> {
    for r in records {
        if dao::get_deployment_conn(conn, &r.extension_id)
            .map_err(|e| e.to_string())?
            .is_some()
        {
            return Err(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: deployment still present before disable commit; preserved",
                r.extension_id
            ));
        }
        if target_digest(Path::new(&r.target_key))?.is_some() {
            return Err(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target still present before disable commit; preserved",
                r.extension_id
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static TOGGLE_BEFORE_FINISH_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_toggle_before_finish_hook() {
    TOGGLE_BEFORE_FINISH_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().take() {
            f();
        }
    });
}

#[cfg(test)]
thread_local! {
    static TOGGLE_BEFORE_UNDEPLOY_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(&str)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_toggle_before_undeploy_hook(ext_id: &str) {
    TOGGLE_BEFORE_UNDEPLOY_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().as_mut() {
            f(ext_id);
        }
    });
}

/// 根据仓库内实际目标路径计算规范 Antigravity 技能 ID（`skill-<rel>`），避免使用展示名或重复加 `skill-`。
pub(crate) fn canonical_skill_extension_id(home: &Path, dest_dir: &Path) -> Result<String, String> {
    let skills_root = home_skills(home);
    let rel = dest_dir.strip_prefix(&skills_root).map_err(|_| {
        format!(
            "ANTIGRAVITY_INVALID_REPO_ID: repo path {} outside skills root {}",
            dest_dir.display(),
            skills_root.display()
        )
    })?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(s) => parts.push(s.to_string_lossy().to_string()),
            _ => {
                return Err(format!(
                    "ANTIGRAVITY_INVALID_REPO_ID: invalid repo skill path {}",
                    dest_dir.display()
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err("ANTIGRAVITY_INVALID_REPO_ID: empty skill relative path".into());
    }
    Ok(format!("skill-{}", parts.join("/")))
}

fn dir_contains_nested_skill(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() && !p.is_symlink() {
            if p.join("SKILL.md").exists() || dir_contains_nested_skill(&p) {
                return true;
            }
        }
    }
    false
}

fn ensure_skill_repo_target_safe(
    home: &Path,
    conn: &Connection,
    dest_dir: &Path,
    ext_id: &str,
) -> Result<(), String> {
    let skills_root = home_skills(home);
    let rel = dest_dir.strip_prefix(&skills_root).map_err(|_| {
        format!(
            "ANTIGRAVITY_INVALID_REPO_ID: repo path {} outside skills root {}",
            dest_dir.display(),
            skills_root.display()
        )
    })?;
    // 1) 检查祖先路径：不得为符号链接、非目录或已有单技能（含 SKILL.md）
    let mut cur = skills_root.clone();
    let comps: Vec<_> = rel.components().collect();
    for comp in comps.iter().take(comps.len().saturating_sub(1)) {
        cur.push(comp.as_os_str());
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() || cur.join("SKILL.md").exists()
                {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: ancestor path {} is a link, file, or existing single skill; preserving",
                        cur.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: failed to inspect ancestor {}: {e}",
                    cur.display()
                ));
            }
        }
    }

    // 2) 检查目标自身：仅允许已存在的合法单技能普通目录，拒绝套件、未接管非技能目录、符号链接与嵌套冲突
    match std::fs::symlink_metadata(dest_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: repo target {} is symlink or non-directory; preserving",
                    dest_dir.display()
                ));
            }
            let skill_md = dest_dir.join("SKILL.md");
            let skill_md_ok = std::fs::symlink_metadata(&skill_md)
                .map(|m| !m.file_type().is_symlink() && m.is_file())
                .unwrap_or(false);
            if !skill_md_ok || dir_contains_nested_skill(dest_dir) {
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: repo target {} is an existing suite or unmanaged non-skill directory; preserving",
                    dest_dir.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: failed to inspect repo target {}: {e}",
                dest_dir.display()
            ));
        }
    }

    // 3) 检查是否存在子项 Antigravity 引用（防套件/嵌套引用漏查）
    let child_prefix = format!("{}/", ext_id.to_lowercase());
    let has_child_ref = dao::list_deployments_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?
        .iter()
        .any(|d| d.extension_id.to_lowercase().starts_with(&child_prefix))
        || dao::list_disabled_deployments_conn(conn)
            .map_err(|e| {
                format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}")
            })?
            .iter()
            .any(|d| d.extension_id.to_lowercase().starts_with(&child_prefix))
        || dao::list_base_deployments_conn(conn)
            .map_err(|e| {
                format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}")
            })?
            .iter()
            .any(|b| b.extension_id.to_lowercase().starts_with(&child_prefix))
        || dao::list_operations_conn(conn)
            .map_err(|e| {
                format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}")
            })?
            .iter()
            .any(|o| o.extension_id.to_lowercase().starts_with(&child_prefix));
    if has_child_ref {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: nested Antigravity references exist under {ext_id}; preserving"
        ));
    }
    Ok(())
}

/// 仓库技能写入前统一门禁：未完成预设/启停批次检查 + 套件/目标安全核验 + 覆盖既有源时的唯一恢复源保护。
pub(crate) fn ensure_skill_repo_mutation_ready(
    home: &Path,
    conn: &Connection,
    dest_dir: &Path,
    check_overwrite: bool,
) -> Result<String, String> {
    if super::preset::unfinished_preset_has_skill(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?
    {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset rollback requires recovery first; zero writes"
                .into(),
        );
    }
    if dao::get_toggle_job_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?
        .is_some()
    {
        return Err(
            "ANTIGRAVITY_TOOL_TOGGLE_PENDING: unfinished tool toggle requires recovery first; zero writes"
                .into(),
        );
    }
    let ext_id = canonical_skill_extension_id(home, dest_dir)?;
    ensure_skill_repo_target_safe(home, conn, dest_dir, &ext_id)?;
    if check_overwrite && (dest_dir.exists() || std::fs::symlink_metadata(dest_dir).is_ok()) {
        ensure_repo_overwrite_allowed(home, conn, &ext_id)?;
    }
    Ok(ext_id)
}

/// 卸载技能前检查 Antigravity 全部引用面（活动部署、禁用快照、预设基底、未完成操作/预设/启停）。
/// 任何数据库读取失败均显式报错，绝不吞错放行。
pub(crate) fn check_antigravity_uninstall_references(
    home: &Path,
    conn: &Connection,
    name: &str,
    candidate_ids: &[String],
    ssot_candidates: &[PathBuf],
) -> Result<(), String> {
    if super::preset::unfinished_preset_has_skill(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?
    {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: 存在未完成的 Antigravity 预设回滚，请先在预设页完成恢复后再卸载"
                .into(),
        );
    }
    if dao::get_toggle_job_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?
        .is_some()
    {
        return Err(
            "ANTIGRAVITY_TOOL_TOGGLE_PENDING: 存在未完成的 Antigravity 工具启停任务，请先恢复后再卸载"
                .into(),
        );
    }

    let mut id_keys = std::collections::BTreeSet::new();
    id_keys.insert(format!("skill-{name}").to_lowercase());
    for id in candidate_ids {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            continue;
        }
        id_keys.insert(trimmed.to_lowercase());
        if !trimmed.starts_with("skill-") {
            id_keys.insert(format!("skill-{trimmed}").to_lowercase());
        }
    }
    for path in ssot_candidates {
        if path.exists() || std::fs::symlink_metadata(path).is_ok() {
            if let Ok(cid) = canonical_skill_extension_id(home, path) {
                id_keys.insert(cid.to_lowercase());
            }
        }
    }

    let ops = dao::list_operations_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?;
    if ops
        .iter()
        .any(|op| id_keys.contains(&op.extension_id.to_lowercase()))
    {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_RECOVERY_FAIL: 技能 {name} 存在未完成的 Antigravity 部署或撤销操作，请先在 Antigravity 资源页恢复后再卸载"
        ));
    }

    let deps = dao::list_deployments_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?;
    if deps
        .iter()
        .any(|d| id_keys.contains(&d.extension_id.to_lowercase()))
    {
        return Err(format!(
            "ANTIGRAVITY_UNINSTALL_REFERENCED: 技能 {name} 仍处于 Antigravity 受管部署，请先在 Antigravity 资源页撤销分配后再卸载"
        ));
    }

    let disabled = dao::list_disabled_deployments_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?;
    if disabled
        .iter()
        .any(|d| id_keys.contains(&d.extension_id.to_lowercase()))
    {
        return Err(format!(
            "ANTIGRAVITY_UNINSTALL_REFERENCED: 技能 {name} 仍存在 Antigravity 禁用恢复快照，请先重新启用 Antigravity 并撤销分配后再卸载"
        ));
    }

    let base = dao::list_base_deployments_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: antigravity db read failed: {e}"))?;
    if base
        .iter()
        .any(|b| id_keys.contains(&b.extension_id.to_lowercase()))
    {
        return Err(format!(
            "ANTIGRAVITY_UNINSTALL_REFERENCED: 技能 {name} 仍被 Antigravity 预设基底引用，请先恢复默认预设并撤销分配后再卸载"
        ));
    }

    Ok(())
}

/// 仓库覆盖/导入前拒绝会丢失无独立备份的禁用快照/基底唯一来源。
pub(crate) fn ensure_repo_overwrite_allowed(
    home: &Path,
    conn: &Connection,
    extension_id: &str,
) -> Result<(), String> {
    let disabled = dao::list_disabled_deployments_conn(conn).map_err(|e| e.to_string())?;
    let target_key = extension_id.to_lowercase();
    for r in disabled
        .iter()
        .filter(|r| r.extension_id.to_lowercase() == target_key)
    {
        let ok = r.backup_path.as_deref().is_some_and(|bp| {
            let p = Path::new(bp);
            deploy::managed_work_path(home, p)
                && p.is_dir()
                && package::digest_package(p).ok().as_deref() == Some(r.deployed_digest.as_str())
        });
        if !ok {
            return Err(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: disabled snapshot backup unavailable or corrupt; refusing repo overwrite",
                r.extension_id
            ));
        }
    }
    let base = dao::list_base_deployments_conn(conn).map_err(|e| e.to_string())?;
    for b in base
        .iter()
        .filter(|b| b.extension_id.to_lowercase() == target_key)
    {
        let ok = b.backup_path.as_deref().is_some_and(|bp| {
            let p = Path::new(bp);
            deploy::managed_work_path(home, p)
                && p.is_dir()
                && package::digest_package(p).ok().as_deref() == Some(b.deployed_digest.as_str())
        });
        if !ok {
            return Err(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: base snapshot backup unavailable or corrupt; refusing repo overwrite",
                b.extension_id
            ));
        }
    }
    Ok(())
}

fn recover_deploy_ops_before_toggle(home: &Path, conn: &Connection) -> Vec<String> {
    match deploy::recover_ops(home, conn) {
        Ok(_) => Vec::new(),
        Err(e) => vec![format!(
            "ANTIGRAVITY_DEPLOY_RECOVERY_FAIL: deploy operation recovery failed: {e}; toggle batch preserved"
        )],
    }
}

fn toggle_preset_guard(conn: &Connection) -> Vec<String> {
    match super::preset::has_unfinished_preset_step(conn) {
        Ok(false) => Vec::new(),
        Ok(true) => vec![
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset rollback requires recovery first; toggle preserved"
                .into(),
        ],
        Err(e) => vec![e],
    }
}

fn toggle_job_guard(conn: &Connection) -> Result<(), String> {
    match dao::get_toggle_job_conn(conn) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(
            "ANTIGRAVITY_TOOL_TOGGLE_PENDING: unfinished tool toggle requires recovery first; zero writes"
                .into(),
        ),
        Err(e) => Err(e.to_string()),
    }
}

/// 禁用批次任何撤销动作前重新校验整批恢复来源；异常时停止并保留全部现场。
fn validate_disabled_sources(
    home: &Path,
    records: &[dao::DisabledDeploymentRecord],
) -> Result<(), String> {
    for r in records {
        if let Some(bp) = r.backup_path.as_deref() {
            let p = Path::new(bp);
            if !deploy::managed_work_path(home, p)
                || !p.is_dir()
                || package::digest_package(p).ok().as_deref() != Some(r.deployed_digest.as_str())
            {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: disable snapshot backup unavailable or corrupt; preserved",
                    r.extension_id
                ));
            }
        } else {
            let name = r.extension_id.strip_prefix("skill-").ok_or_else(|| {
                format!(
                    "ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}",
                    r.extension_id
                )
            })?;
            let repo = home_skills(home).join(name);
            if package::digest_package(&repo).ok().as_deref() != Some(r.deployed_digest.as_str()) {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: disable snapshot source unavailable; preserved",
                    r.extension_id
                ));
            }
        }
    }
    Ok(())
}

/// 同一 SQLite 事务内更新工具开关、收尾快照/批次（目标工具为 Antigravity）。
fn finish_toggle_tx(conn: &Connection, enabled: bool, delete_snapshot: bool) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("toggle finish transaction failed: {e}"))?;
    if delete_snapshot {
        dao::delete_disabled_deployments_conn(&tx).map_err(|e| e.to_string())?;
    }
    dao::delete_enable_actions_conn(&tx).map_err(|e| e.to_string())?;
    dao::delete_toggle_job_conn(&tx).map_err(|e| e.to_string())?;
    crate::database::dao::agent_tool::ensure_tool_rows_conn(&tx).map_err(|e| e.to_string())?;
    if !enabled {
        crate::database::dao::antigravity_control::change_tool_epoch(&tx)
            .map_err(|e| e.to_string())?;
    }
    let updated = tx
        .execute(
            "UPDATE agent_tools SET enabled = ?2 WHERE id = ?1",
            rusqlite::params!["antigravity", enabled as i64],
        )
        .map_err(|e| e.to_string())?;
    if updated != 1 {
        return Err(format!(
            "toggle finish tool row update affected {updated} rows; preserved"
        ));
    }
    tx.commit()
        .map_err(|e| format!("toggle finish commit failed: {e}"))
}

fn set_toggle_job_phase(
    conn: &Connection,
    target_enabled: bool,
    phase: &str,
) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("toggle job phase transaction failed: {e}"))?;
    dao::save_toggle_job_conn(&tx, target_enabled, phase).map_err(|e| e.to_string())?;
    tx.commit()
        .map_err(|e| format!("toggle job phase commit failed: {e}"))
}

enum EnableState {
    Done,
    NeedRestore(PathBuf),
    NeedRedeploy(PathBuf),
}

fn classify_enable_record(
    home: &Path,
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
) -> Result<EnableState, String> {
    let target = PathBuf::from(&r.target_key);
    let target_d = target_digest(&target)?;
    let cur = dao::get_deployment_conn(conn, &r.extension_id).map_err(|e| e.to_string())?;
    match cur {
        Some(cur) => {
            if cur.scope != r.scope
                || cur.target_key != r.target_key
                || cur.deployed_digest != r.deployed_digest
            {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: restore slot already has a deployment".into(),
                );
            }
            match target_d {
                Some(actual) if actual == r.deployed_digest => Ok(EnableState::Done),
                None => Ok(EnableState::NeedRedeploy(source_for_disabled(home, r)?)),
                Some(_) => Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: restored target externally modified; preserving"
                        .into(),
                ),
            }
        }
        None => match target_d {
            Some(_) => {
                Err("ANTIGRAVITY_DEPLOY_CONFLICT: restore target occupied; preserving".into())
            }
            None => Ok(EnableState::NeedRestore(source_for_disabled(home, r)?)),
        },
    }
}

fn prepare_enable_action(
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
) -> Result<(), String> {
    dao::upsert_enable_action_conn(
        conn,
        &dao::EnableActionRecord {
            extension_id: r.extension_id.clone(),
            scope: r.scope.clone(),
            target_key: r.target_key.clone(),
            deployed_digest: r.deployed_digest.clone(),
            revision: r.revision,
            target_identity: String::new(),
            phase: "prepared".into(),
        },
    )
    .map_err(|e| format!("enable action persist failed: {e}; preserved"))
}

fn mark_enable_action_applied(
    _home: &Path,
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
) -> Result<(), String> {
    let cur = dao::get_deployment_conn(conn, &r.extension_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "enable deployment record missing after apply; preserved".to_string())?;
    if cur.scope != r.scope
        || cur.target_key != r.target_key
        || cur.deployed_digest != r.deployed_digest
    {
        return Err("ANTIGRAVITY_DEPLOY_CONFLICT: enable result ledger mismatch; preserved".into());
    }
    let target = PathBuf::from(&r.target_key);
    if target_digest(&target)?.as_deref() != Some(r.deployed_digest.as_str()) {
        return Err("ANTIGRAVITY_DEPLOY_CONFLICT: enable result target mismatch; preserved".into());
    }
    let identity = dao::get_deployment_identity_conn(conn, &r.extension_id)
        .map_err(|e| format!("deployment identity read failed: {e}; preserved"))?
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            "ANTIGRAVITY_DEPLOY_CONFLICT: verified deployment identity unavailable; preserved"
                .to_string()
        })?;
    if deploy::target_fs_identity(&target).as_deref() != Some(identity.as_str()) {
        return Err(
            "ANTIGRAVITY_DEPLOY_CONFLICT: target identity mismatch after deployment; external replacement preserved"
                .into(),
        );
    }
    dao::upsert_enable_action_conn(
        conn,
        &dao::EnableActionRecord {
            extension_id: r.extension_id.clone(),
            scope: r.scope.clone(),
            target_key: r.target_key.clone(),
            deployed_digest: r.deployed_digest.clone(),
            revision: cur.revision,
            target_identity: identity,
            phase: "applied".into(),
        },
    )
    .map_err(|e| format!("enable action update failed: {e}; preserved"))
}

fn verify_enable_action_applied(
    _home: &Path,
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
) -> Result<(), String> {
    let act = dao::get_enable_action_conn(conn, &r.extension_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: enable action ownership record missing; preserved",
                r.extension_id
            )
        })?;
    if act.phase != "applied" || act.target_identity.is_empty() {
        return Err(format!(
            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: enable action incomplete ownership proof; preserved",
            r.extension_id
        ));
    }
    if act.scope != r.scope
        || act.target_key != r.target_key
        || act.deployed_digest != r.deployed_digest
    {
        return Err(format!(
            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: enable action does not match disabled snapshot; preserved",
            r.extension_id
        ));
    }
    let cur = dao::get_deployment_conn(conn, &r.extension_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored deployment missing; preserved",
                r.extension_id
            )
        })?;
    if cur.scope != r.scope
        || cur.target_key != r.target_key
        || cur.deployed_digest != r.deployed_digest
        || cur.revision != act.revision
    {
        return Err(format!(
            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored deployment differs from enable action; preserved",
            r.extension_id
        ));
    }
    let persisted = dao::get_deployment_identity_conn(conn, &r.extension_id)
        .map_err(|e| format!("deployment identity read failed: {e}; preserved"))?
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: verified deployment identity unavailable; preserved",
                r.extension_id
            )
        })?;
    if persisted != act.target_identity {
        return Err(format!(
            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: deployment identity differs from enable action; preserved",
            r.extension_id
        ));
    }
    let target = PathBuf::from(&r.target_key);
    if target_digest(&target)?.as_deref() != Some(r.deployed_digest.as_str()) {
        return Err(format!(
            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored target missing or mismatched; preserved",
            r.extension_id
        ));
    }
    if deploy::target_fs_identity(&target).as_deref() != Some(act.target_identity.as_str()) {
        return Err(format!(
            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target identity mismatch before toggle commit; external replacement preserved",
            r.extension_id
        ));
    }
    Ok(())
}

#[cfg(test)]
fn apply_enable_state(
    home: &Path,
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
    state: EnableState,
) -> Result<(), String> {
    apply_enable_state_checked(home, conn, r, state, false)
}

fn apply_enable_state_checked(
    home: &Path,
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
    state: EnableState,
    require_ownership: bool,
) -> Result<(), String> {
    match state {
        EnableState::Done => {
            // 中断续办：已恢复项保持；prepared 仅用底层持久身份补记，applied 续办亦须逐一核对。
            let act =
                dao::get_enable_action_conn(conn, &r.extension_id).map_err(|e| e.to_string())?;
            if require_ownership {
                let act = act.ok_or_else(|| {
                    format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored state has no enable-batch ownership record; preserved",
                        r.extension_id
                    )
                })?;
                if act.phase == "prepared" && act.target_identity.is_empty() {
                    mark_enable_action_applied(home, conn, r)?;
                }
                verify_enable_action_applied(home, conn, r)?;
            } else if let Some(act) = act {
                if act.phase == "prepared" && act.target_identity.is_empty() {
                    mark_enable_action_applied(home, conn, r)?;
                }
            }
            restore_assignment_snapshot(conn, r)
        }
        EnableState::NeedRestore(source) => {
            let name = r.extension_id.strip_prefix("skill-").ok_or_else(|| {
                format!(
                    "ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}",
                    r.extension_id
                )
            })?;
            let scope = match r.scope.as_str() {
                "shared" => Scope::Shared,
                "cliOnly" => Scope::CliOnly,
                other => {
                    return Err(format!(
                        "ANTIGRAVITY_BAD_DEPLOY_SCOPE: bad deploy scope: {other}"
                    ))
                }
            };
            prepare_enable_action(conn, r)?;
            deploy::deploy_skill_engine_expected(
                home,
                conn,
                &r.extension_id,
                name,
                scope,
                &source,
                &r.deployed_digest,
            )
            .map_err(|e| e.to_string())?;
            mark_enable_action_applied(home, conn, r)?;
            restore_assignment_snapshot(conn, r)
        }
        EnableState::NeedRedeploy(source) => {
            let name = r.extension_id.strip_prefix("skill-").ok_or_else(|| {
                format!(
                    "ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}",
                    r.extension_id
                )
            })?;
            let scope = match r.scope.as_str() {
                "shared" => Scope::Shared,
                "cliOnly" => Scope::CliOnly,
                other => {
                    return Err(format!(
                        "ANTIGRAVITY_BAD_DEPLOY_SCOPE: bad deploy scope: {other}"
                    ))
                }
            };
            prepare_enable_action(conn, r)?;
            deploy::redeploy_missing_engine_expected(
                home,
                conn,
                &r.extension_id,
                name,
                scope,
                &source,
                &r.deployed_digest,
            )
            .map(|_| ())
            .map_err(|e| e.to_string())?;
            mark_enable_action_applied(home, conn, r)?;
            restore_assignment_snapshot(conn, r)
        }
    }
}

struct ToggleSafetyBackups {
    root: PathBuf,
    entries: Vec<(String, PathBuf, String)>,
}

fn set_safety_conflict(
    conn: &Connection,
    conflict: bool,
    conflict_ext: Option<&str>,
) -> Result<(), String> {
    dao::set_toggle_job_safety_conflict_conn(conn, conflict, conflict_ext)
        .map_err(|e| format!("safety conflict flag update failed: {e}; preserved"))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToggleRepairMeta {
    kind: String,
    extension_id: String,
    dest: String,
    temp_path: String,
    quarantine_path: String,
    expected_digest: String,
    corrupt_digest: String,
}

#[cfg(test)]
fn set_repair_meta(conn: &Connection, meta: Option<&ToggleRepairMeta>) -> Result<(), String> {
    let json = match meta {
        Some(m) => Some(serde_json::to_string(m).map_err(|e| e.to_string())?),
        None => None,
    };
    dao::set_toggle_job_repair_json_conn(conn, json.as_deref())
        .map_err(|e| format!("repair state persist failed: {e}; preserved"))
}

fn set_repair_state(
    conn: &Connection,
    meta: Option<&ToggleRepairMeta>,
    conflict: bool,
    conflict_ext: Option<&str>,
) -> Result<(), String> {
    let json = match meta {
        Some(m) => Some(serde_json::to_string(m).map_err(|e| e.to_string())?),
        None => None,
    };
    dao::set_toggle_job_repair_state_conn(conn, json.as_deref(), conflict, conflict_ext)
        .map_err(|e| format!("repair state persist failed: {e}; preserved"))
}

fn cleanup_quarantine_verified(home: &Path, quarantine: &Path, corrupt_digest: &str) {
    if !deploy::managed_work_path(home, quarantine) || quarantine.is_symlink() {
        return;
    }
    let is_dir = match std::fs::symlink_metadata(quarantine) {
        Ok(m) => m.is_dir() && !m.file_type().is_symlink(),
        Err(_) => return,
    };
    if !is_dir {
        return;
    }
    if package::digest_package(quarantine).ok().as_deref() != Some(corrupt_digest) {
        return;
    }
    let _ = std::fs::remove_dir_all(quarantine);
}

fn resume_pending_repair(
    home: &Path,
    conn: &Connection,
    job: &dao::ToggleJobRecord,
    records: &[dao::DisabledDeploymentRecord],
) -> Result<(), String> {
    let Some(json) = job.repair_json.as_deref() else {
        return Ok(());
    };
    let meta: ToggleRepairMeta = serde_json::from_str(json)
        .map_err(|_| "ANTIGRAVITY_REPAIR_CONFLICT: corrupt repair state; preserved".to_string())?;
    let Some(record) = records.iter().find(|r| r.extension_id == meta.extension_id) else {
        return Err("ANTIGRAVITY_REPAIR_CONFLICT: repair record missing; preserved".into());
    };
    if record.deployed_digest != meta.expected_digest {
        return Err(
            "ANTIGRAVITY_REPAIR_CONFLICT: repair expected digest changed; preserved".into(),
        );
    }
    let dest = PathBuf::from(&meta.dest);
    let tmp = PathBuf::from(&meta.temp_path);
    let quarantine = PathBuf::from(&meta.quarantine_path);
    if !deploy::managed_work_path(home, &dest) || !deploy::managed_work_path(home, &tmp) {
        return Err("ANTIGRAVITY_REPAIR_CONFLICT: repair paths unsafe; preserved".into());
    }
    let dir_state = |path: &Path| -> Result<&'static str, String> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok("missing"),
            Err(_) => {
                Err("ANTIGRAVITY_REPAIR_CONFLICT: repair path lstat failed; preserved".into())
            }
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                Err("ANTIGRAVITY_REPAIR_CONFLICT: repair path changed type; preserved".into())
            }
            Ok(_) => Ok("present"),
        }
    };
    let tmp_state = dir_state(&tmp)?;
    let tmp_valid = match tmp_state {
        "missing" => false,
        "present" => match package::digest_package(&tmp) {
            Ok(d) if d == meta.expected_digest => true,
            Ok(_) => {
                return Err(
                    "ANTIGRAVITY_REPAIR_CONFLICT: repair temp digest mismatch; preserved".into(),
                );
            }
            Err(_) => {
                return Err(
                    "ANTIGRAVITY_REPAIR_CONFLICT: repair temp unreadable; preserved".into(),
                );
            }
        },
        _ => false,
    };
    let dest_state = match dir_state(&dest)? {
        "missing" => "missing",
        "present" => match package::digest_package(&dest) {
            Ok(d) if d == meta.expected_digest => "valid",
            Ok(d) if d == meta.corrupt_digest => "corrupt",
            Ok(_) => {
                return Err(
                    "ANTIGRAVITY_REPAIR_CONFLICT: repair dest external content changed; preserved"
                        .into(),
                );
            }
            Err(_) => {
                return Err(
                    "ANTIGRAVITY_REPAIR_CONFLICT: repair dest unreadable; preserved".into(),
                );
            }
        },
        _ => unreachable!(),
    };
    if dest_state == "valid" {
        if tmp_valid {
            if let Err(e) = std::fs::remove_dir_all(&tmp) {
                return Err(format!(
                    "ANTIGRAVITY_REPAIR_CONFLICT: verified temp cleanup failed: {e}; preserved at {}",
                    tmp.display()
                ));
            }
        } else if tmp_state == "present" {
            return Err("ANTIGRAVITY_REPAIR_CONFLICT: leftover temp invalid; preserved".into());
        }
        cleanup_quarantine_verified(home, &quarantine, &meta.corrupt_digest);
        set_repair_state(conn, None, false, None)?;
        return Ok(());
    }
    if !tmp_valid {
        return Err("ANTIGRAVITY_REPAIR_CONFLICT: pending repair temp invalid; preserved".into());
    }
    if !deploy::managed_work_path(home, &quarantine) || quarantine.is_symlink() {
        return Err("ANTIGRAVITY_REPAIR_CONFLICT: quarantine path unsafe; preserved".into());
    }
    let q_state = dir_state(&quarantine)?;
    if dest_state == "corrupt" && q_state == "missing" {
        if let Err(e) = std::fs::rename(&dest, &quarantine) {
            return Err(format!(
                "ANTIGRAVITY_REPAIR_CONFLICT: quarantine resume failed: {e}; preserved"
            ));
        }
        let q_ok = package::digest_package(&quarantine).ok().as_deref()
            == Some(meta.corrupt_digest.as_str());
        if !q_ok {
            return Err(
                "ANTIGRAVITY_REPAIR_CONFLICT: quarantined identity mismatch on resume; preserved"
                    .into(),
            );
        }
    } else if dest_state == "missing" && q_state == "present" {
        if package::digest_package(&quarantine).ok().as_deref()
            != Some(meta.corrupt_digest.as_str())
        {
            return Err(
                "ANTIGRAVITY_REPAIR_CONFLICT: quarantine identity mismatch; preserved".into(),
            );
        }
    } else {
        return Err("ANTIGRAVITY_REPAIR_CONFLICT: repair state unrecognized; preserved".into());
    }
    if let Err(e) = std::fs::rename(&tmp, &dest) {
        return Err(format!(
            "ANTIGRAVITY_REPAIR_CONFLICT: repair install resume failed: {e}; preserved"
        ));
    }
    if package::digest_package(&dest).ok().as_deref() != Some(meta.expected_digest.as_str()) {
        return Err(
            "ANTIGRAVITY_REPAIR_CONFLICT: repair readback mismatch on resume; preserved".into(),
        );
    }
    cleanup_quarantine_verified(home, &quarantine, &meta.corrupt_digest);
    set_repair_state(conn, None, false, None)?;
    Ok(())
}

fn is_conflict_message(msg: &str) -> bool {
    msg.contains("changed during repair")
        || msg.contains("changed type during repair")
        || msg.contains("disappeared during repair")
        || msg.contains("appeared concurrently")
        || msg.contains("identity mismatch")
        || msg.contains("readback mismatch")
}

fn open_or_create_toggle_safety_backups(
    home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
    tag: &str,
) -> Result<ToggleSafetyBackups, String> {
    let mut job = dao::get_toggle_job_conn(conn)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            "ANTIGRAVITY_DEPLOY_CONFLICT: toggle job missing for safety backup".to_string()
        })?;
    if job.repair_json.is_some() {
        resume_pending_repair(home, conn, &job, records)?;
        job = dao::get_toggle_job_conn(conn)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                "ANTIGRAVITY_DEPLOY_CONFLICT: toggle job missing after repair".to_string()
            })?;
    }
    if job.safety_conflict {
        let checked_records: Vec<&dao::DisabledDeploymentRecord> =
            match job.safety_conflict_ext.as_deref() {
                Some(ext) => records.iter().filter(|r| r.extension_id == ext).collect(),
                None => records.iter().collect(),
            };
        let snapshots_valid = if checked_records.is_empty() {
            false
        } else {
            checked_records.iter().all(|r| {
                r.backup_path.as_deref().map(Path::new).is_some_and(|p| {
                    deploy::managed_work_path(home, p)
                        && std::fs::symlink_metadata(p)
                            .map(|m| m.is_dir() && !m.file_type().is_symlink())
                            .unwrap_or(false)
                        && package::digest_package(p).ok().as_deref()
                            == Some(r.deployed_digest.as_str())
                })
            })
        };
        let safety_valid = job.safety_dir.as_deref().is_some_and(|dir| {
            let root = Path::new(dir);
            if !deploy::managed_work_path(home, root)
                || std::fs::symlink_metadata(root)
                    .map(|m| !m.is_dir() || m.file_type().is_symlink())
                    .unwrap_or(true)
            {
                return false;
            }
            checked_records.iter().all(|r| {
                if r.backup_path.is_none() {
                    return true;
                }
                let dest = root.join(super::fs_token("safe", &r.extension_id));
                deploy::managed_work_path(home, &dest)
                    && std::fs::symlink_metadata(&dest)
                        .map(|m| m.is_dir() && !m.file_type().is_symlink())
                        .unwrap_or(false)
                    && package::digest_package(&dest).ok().as_deref()
                        == Some(r.deployed_digest.as_str())
            })
        });
        if snapshots_valid && safety_valid {
            set_safety_conflict(conn, false, None)?;
        } else {
            return Err(
                "ANTIGRAVITY_REPAIR_CONFLICT: unresolved backup repair conflict; preserved".into(),
            );
        }
    }
    let (root, persisted) = match job.safety_dir.as_deref() {
        Some(dir) => {
            let p = PathBuf::from(dir);
            if !deploy::managed_work_path(home, &p) {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: persisted safety dir outside managed work root; preserved"
                        .into(),
                );
            }
            (p, true)
        }
        None => (
            deploy::work_root(home)
                .join("tool-disabled")
                .join(run_token(tag)),
            false,
        ),
    };
    if !root.exists() {
        std::fs::create_dir_all(&root).map_err(|e| {
            format!("ANTIGRAVITY_DEPLOY_CONFLICT: safety backup mkdir failed: {e}; preserved")
        })?;
    }
    if !persisted {
        if let Err(e) = dao::set_toggle_job_safety_conn(conn, Some(&root.to_string_lossy())) {
            let _ = std::fs::remove_dir(&root);
            return Err(format!("toggle safety dir persist failed: {e}; preserved"));
        }
    }
    let mut entries = Vec::new();
    let build_result: Result<(), String> = (|| {
        for r in records {
            let Some(bp) = r.backup_path.as_deref() else {
                continue;
            };
            let dest = root.join(super::fs_token("safe", &r.extension_id));
            enum BackupPathState {
                Missing,
                Corrupt(String),
                Valid,
            }
            let dest_state = match std::fs::symlink_metadata(&dest) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => BackupPathState::Missing,
                Err(e) => {
                    return Err(format!(
                        "{}: safety backup lstat failed: {e}; preserved",
                        r.extension_id
                    ));
                }
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(format!(
                        "{}: safety backup path is a symlink; preserved",
                        r.extension_id
                    ));
                }
                Ok(meta) if !meta.is_dir() => {
                    return Err(format!(
                        "{}: safety backup path occupied by non-directory; preserved",
                        r.extension_id
                    ));
                }
                Ok(_) => match package::digest_package(&dest) {
                    Ok(d) if d == r.deployed_digest => BackupPathState::Valid,
                    Ok(d) => BackupPathState::Corrupt(d),
                    Err(e) => {
                        return Err(format!(
                            "{}: safety backup unreadable: {e}; preserved",
                            r.extension_id
                        ));
                    }
                },
            };
            if !matches!(dest_state, BackupPathState::Valid) {
                let snapshot_bp = Path::new(bp);
                let snapshot_meta = match std::fs::symlink_metadata(snapshot_bp) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Err(format!(
                            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: disable snapshot backup unavailable or corrupt; preserved",
                            r.extension_id
                        ));
                    }
                    Err(e) => {
                        return Err(format!(
                            "{}: disable snapshot backup lstat failed: {e}; preserved",
                            r.extension_id
                        ));
                    }
                };
                if snapshot_meta.file_type().is_symlink()
                    || !snapshot_meta.is_dir()
                    || !deploy::managed_work_path(home, snapshot_bp)
                {
                    return Err(format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: disable snapshot backup unavailable or corrupt; preserved",
                        r.extension_id
                    ));
                }
                match package::digest_package(snapshot_bp) {
                    Ok(d) if d == r.deployed_digest => {}
                    Ok(_) => {
                        return Err(format!(
                            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: disable snapshot backup unavailable or corrupt; preserved",
                            r.extension_id
                        ));
                    }
                    Err(e) => {
                        return Err(format!(
                            "{}: disable snapshot backup unreadable: {e}; preserved",
                            r.extension_id
                        ));
                    }
                }
                // 每次修复使用独立唯一暂存路径；中断遗留目录不覆盖、不误删。
                let tmp = root.join(run_token("safe-new"));
                if std::fs::symlink_metadata(&tmp).is_ok() {
                    return Err(format!(
                        "{}: safety backup temp path already occupied; preserved at {}",
                        r.extension_id,
                        tmp.display()
                    ));
                }
                if let Err(e) = package::copy_package(snapshot_bp, &tmp) {
                    return Err(format!(
                        "{}: safety backup copy failed: {e}; temp preserved at {}",
                        r.extension_id,
                        tmp.display()
                    ));
                }
                match package::digest_package(&tmp) {
                    Ok(d) if d == r.deployed_digest => {}
                    Ok(_) => {
                        return Err(format!(
                            "{}: safety backup digest mismatch; temp preserved at {}",
                            r.extension_id,
                            tmp.display()
                        ));
                    }
                    Err(e) => {
                        return Err(format!(
                            "{}: safety backup unreadable after copy: {e}; temp preserved at {}",
                            r.extension_id,
                            tmp.display()
                        ));
                    }
                }
                match dest_state {
                    BackupPathState::Missing => {
                        if let Ok(meta) = std::fs::symlink_metadata(&dest) {
                            let _ = meta;
                            return Err(format!(
                                "{}: safety backup path appeared concurrently; preserved at {} / {}",
                                r.extension_id,
                                dest.display(),
                                tmp.display()
                            ));
                        }
                        if let Err(e) = std::fs::rename(&tmp, &dest) {
                            return Err(format!(
                                "{}: safety backup install failed: {e}; new copy preserved at {}",
                                r.extension_id,
                                tmp.display()
                            ));
                        }
                        match package::digest_package(&dest) {
                            Ok(d) if d == r.deployed_digest => {}
                            Ok(_) | Err(_) => {
                                return Err(format!(
                                    "{}: safety backup readback mismatch at {}; new copy preserved at {}",
                                    r.extension_id,
                                    dest.display(),
                                    tmp.display()
                                ));
                            }
                        }
                    }
                    BackupPathState::Corrupt(initial_digest) => {
                        let meta = match std::fs::symlink_metadata(&dest) {
                            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => m,
                            Ok(_) => {
                                return Err(format!(
                                    "{}: safety backup path changed type during repair; preserved at {}",
                                    r.extension_id,
                                    dest.display()
                                ));
                            }
                            Err(e) => {
                                return Err(format!(
                                    "{}: safety backup disappeared during repair: {e}; preserved at {}",
                                    r.extension_id,
                                    tmp.display()
                                ));
                            }
                        };
                        let _ = meta;
                        let current_digest = match package::digest_package(&dest) {
                            Ok(d) => d,
                            Err(e) => {
                                return Err(format!(
                                    "{}: safety backup unreadable during repair: {e}; preserved",
                                    r.extension_id
                                ));
                            }
                        };
                        if current_digest != initial_digest {
                            return Err(format!(
                                "{}: safety backup changed during repair; preserved at {}",
                                r.extension_id,
                                dest.display()
                            ));
                        }
                        let quarantine = root.join(run_token("corrupt"));
                        if std::fs::symlink_metadata(&quarantine).is_ok() {
                            return Err(format!(
                                "{}: quarantine path occupied; preserved at {}",
                                r.extension_id,
                                quarantine.display()
                            ));
                        }
                        let meta = ToggleRepairMeta {
                            kind: "safety".into(),
                            extension_id: r.extension_id.clone(),
                            dest: dest.to_string_lossy().to_string(),
                            temp_path: tmp.to_string_lossy().to_string(),
                            quarantine_path: quarantine.to_string_lossy().to_string(),
                            expected_digest: r.deployed_digest.clone(),
                            corrupt_digest: initial_digest.clone(),
                        };
                        set_repair_state(conn, Some(&meta), true, Some(&r.extension_id))?;
                        if let Err(e) = std::fs::rename(&dest, &quarantine) {
                            return Err(format!(
                                "{}: corrupt safety backup quarantine failed: {e}; temp preserved at {}",
                                r.extension_id,
                                tmp.display()
                            ));
                        }
                        let q_ok = std::fs::symlink_metadata(&quarantine)
                            .map(|m| m.is_dir() && !m.file_type().is_symlink())
                            .unwrap_or(false)
                            && package::digest_package(&quarantine).ok().as_deref()
                                == Some(initial_digest.as_str());
                        if !q_ok {
                            return Err(format!(
                                "{}: quarantined object identity mismatch; preserved at {} and {}",
                                r.extension_id,
                                quarantine.display(),
                                tmp.display()
                            ));
                        }
                        if let Err(e) = std::fs::rename(&tmp, &dest) {
                            return Err(format!(
                                "{}: safety backup install failed: {e}; preserved at {} and {}",
                                r.extension_id,
                                quarantine.display(),
                                tmp.display()
                            ));
                        }
                        match package::digest_package(&dest) {
                            Ok(d) if d == r.deployed_digest => {}
                            Ok(_) | Err(_) => {
                                return Err(format!(
                                    "{}: safety backup readback mismatch; preserved at {} and {}",
                                    r.extension_id,
                                    quarantine.display(),
                                    dest.display()
                                ));
                            }
                        }
                        cleanup_quarantine_verified(home, &quarantine, &initial_digest);
                        set_repair_state(conn, None, false, None)?;
                    }
                    BackupPathState::Valid => {}
                }
            }
            entries.push((r.extension_id.clone(), dest, r.deployed_digest.clone()));
        }
        Ok(())
    })();
    if let Err(e) = build_result {
        if is_conflict_message(&e) {
            let ext = e.split(':').next().unwrap_or("").trim();
            let ext_opt = (!ext.is_empty()).then_some(ext);
            if let Err(flag_err) = set_safety_conflict(conn, true, ext_opt) {
                return Err(format!("{e}; {flag_err}"));
            }
        }
        let nonempty = root
            .read_dir()
            .map(|mut it| it.next().is_some())
            .unwrap_or(false);
        if !persisted && !nonempty {
            let _ = std::fs::remove_dir(&root);
        }
        if nonempty {
            return Err(format!(
                "{e}; safety backups/preserved objects remain at {}",
                root.display()
            ));
        }
        return Err(e);
    }
    Ok(ToggleSafetyBackups { root, entries })
}

fn ensure_snapshot_backups_with_safety(
    home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
    safety: &ToggleSafetyBackups,
) -> Result<(), String> {
    let res = ensure_snapshot_backups_with_safety_inner(home, conn, records, safety);
    if let Err(ref e) = res {
        if is_conflict_message(e) {
            let ext = e.split(':').next().unwrap_or("").trim();
            let ext_opt = (!ext.is_empty()).then_some(ext);
            if let Err(flag_err) = set_safety_conflict(conn, true, ext_opt) {
                return Err(format!("{e}; {flag_err}"));
            }
        }
    }
    res
}

fn ensure_snapshot_backups_with_safety_inner(
    home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
    safety: &ToggleSafetyBackups,
) -> Result<(), String> {
    enum SnapshotState {
        Missing,
        Corrupt(String),
        Valid,
    }
    for r in records {
        let bp = r.backup_path.as_deref().map(Path::new);
        let bp_managed = bp.is_some_and(|p| deploy::managed_work_path(home, p));
        let state = match bp {
            Some(p) if bp_managed => match std::fs::symlink_metadata(p) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => SnapshotState::Missing,
                Err(e) => {
                    return Err(format!(
                        "{}: snapshot backup lstat failed: {e}; preserved",
                        r.extension_id
                    ));
                }
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: snapshot backup path is a symlink; preserved",
                        r.extension_id
                    ));
                }
                Ok(meta) if !meta.is_dir() => {
                    return Err(format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: snapshot backup path occupied by non-directory; preserved",
                        r.extension_id
                    ));
                }
                Ok(_) => match package::digest_package(p) {
                    Ok(d) if d == r.deployed_digest => SnapshotState::Valid,
                    Ok(d) => SnapshotState::Corrupt(d),
                    Err(e) => {
                        return Err(format!(
                            "{}: snapshot backup unreadable: {e}; preserved",
                            r.extension_id
                        ));
                    }
                },
            },
            _ => {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: disable snapshot backup path unavailable; preserved",
                    r.extension_id
                ));
            }
        };
        if matches!(state, SnapshotState::Valid) {
            continue;
        }
        let bp = bp.expect("checked managed path");
        let safe = safety
            .entries
            .iter()
            .find(|(id, _, _)| id == &r.extension_id)
            .map(|(_, p, _)| p);
        let Some(safe) = safe else {
            return Err(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: safety backup unavailable; preserved",
                r.extension_id
            ));
        };
        let safe_meta = match std::fs::symlink_metadata(safe) {
            Ok(m) if !m.file_type().is_symlink() && m.is_dir() => m,
            Ok(_) => {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: safety backup unavailable; preserved",
                    r.extension_id
                ));
            }
            Err(e) => {
                return Err(format!(
                    "{}: safety backup unavailable: {e}; preserved",
                    r.extension_id
                ));
            }
        };
        let _ = safe_meta;
        match package::digest_package(safe) {
            Ok(d) if d == r.deployed_digest => {}
            Ok(_) => {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: safety backup corrupt; preserved",
                    r.extension_id
                ));
            }
            Err(e) => {
                return Err(format!(
                    "{}: safety backup unreadable: {e}; preserved",
                    r.extension_id
                ));
            }
        }
        let Some(parent) = bp.parent() else {
            return Err(format!(
                "{}: snapshot backup parent missing; preserved",
                r.extension_id
            ));
        };
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let tmp = parent.join(run_token("repair"));
        if std::fs::symlink_metadata(&tmp).is_ok() {
            return Err(format!(
                "{}: snapshot backup repair temp occupied; preserved at {}",
                r.extension_id,
                tmp.display()
            ));
        }
        if let Err(e) = package::copy_package(safe, &tmp) {
            return Err(format!(
                "{}: snapshot backup repair copy failed: {e}; temp preserved at {}",
                r.extension_id,
                tmp.display()
            ));
        }
        match package::digest_package(&tmp) {
            Ok(d) if d == r.deployed_digest => {}
            Ok(_) => {
                return Err(format!(
                    "{}: snapshot backup repair digest mismatch; temp preserved at {}",
                    r.extension_id,
                    tmp.display()
                ));
            }
            Err(e) => {
                return Err(format!(
                    "{}: snapshot backup repair unreadable: {e}; temp preserved at {}",
                    r.extension_id,
                    tmp.display()
                ));
            }
        }
        match state {
            SnapshotState::Missing => {
                if let Ok(_) = std::fs::symlink_metadata(bp) {
                    return Err(format!(
                        "{}: snapshot backup path appeared concurrently; preserved at {} / {}",
                        r.extension_id,
                        bp.display(),
                        tmp.display()
                    ));
                }
                if let Err(e) = std::fs::rename(&tmp, bp) {
                    return Err(format!(
                        "{}: snapshot backup repair install failed: {e}; new copy preserved at {}",
                        r.extension_id,
                        tmp.display()
                    ));
                }
                if package::digest_package(bp).ok().as_deref() != Some(r.deployed_digest.as_str()) {
                    return Err(format!(
                        "{}: snapshot backup repair readback mismatch; preserved at {}",
                        r.extension_id,
                        bp.display()
                    ));
                }
            }
            SnapshotState::Corrupt(initial_digest) => {
                let bp_meta = match std::fs::symlink_metadata(bp) {
                    Ok(m) if m.is_dir() && !m.file_type().is_symlink() => m,
                    Ok(_) => {
                        return Err(format!(
                            "{}: snapshot backup changed type during repair; preserved at {}",
                            r.extension_id,
                            bp.display()
                        ));
                    }
                    Err(e) => {
                        return Err(format!(
                            "{}: snapshot backup changed during repair: {e}; temp preserved at {}",
                            r.extension_id,
                            tmp.display()
                        ));
                    }
                };
                let _ = bp_meta;
                let current_digest = match package::digest_package(bp) {
                    Ok(d) => d,
                    Err(e) => {
                        return Err(format!(
                            "{}: snapshot backup unreadable during repair: {e}; preserved",
                            r.extension_id
                        ));
                    }
                };
                if current_digest != initial_digest {
                    return Err(format!(
                        "{}: snapshot backup changed during repair; preserved at {}",
                        r.extension_id,
                        bp.display()
                    ));
                }
                let quarantine = parent.join(run_token("quarantine-backup"));
                if std::fs::symlink_metadata(&quarantine).is_ok() {
                    return Err(format!(
                        "{}: backup quarantine path occupied; preserved at {}",
                        r.extension_id,
                        quarantine.display()
                    ));
                }
                let meta = ToggleRepairMeta {
                    kind: "snapshot".into(),
                    extension_id: r.extension_id.clone(),
                    dest: bp.to_string_lossy().to_string(),
                    temp_path: tmp.to_string_lossy().to_string(),
                    quarantine_path: quarantine.to_string_lossy().to_string(),
                    expected_digest: r.deployed_digest.clone(),
                    corrupt_digest: initial_digest.clone(),
                };
                set_repair_state(conn, Some(&meta), true, Some(&r.extension_id))?;
                if let Err(e) = std::fs::rename(bp, &quarantine) {
                    return Err(format!(
                        "{}: corrupt snapshot backup quarantine failed: {e}; temp preserved at {}",
                        r.extension_id,
                        tmp.display()
                    ));
                }
                let q_ok = std::fs::symlink_metadata(&quarantine)
                    .map(|m| m.is_dir() && !m.file_type().is_symlink())
                    .unwrap_or(false)
                    && package::digest_package(&quarantine).ok().as_deref()
                        == Some(initial_digest.as_str());
                if !q_ok {
                    return Err(format!(
                        "{}: quarantined backup identity mismatch; preserved at {} and {}",
                        r.extension_id,
                        quarantine.display(),
                        tmp.display()
                    ));
                }
                if let Err(e) = std::fs::rename(&tmp, bp) {
                    return Err(format!(
                        "{}: snapshot backup repair install failed: {e}; preserved at {} and {}",
                        r.extension_id,
                        quarantine.display(),
                        tmp.display()
                    ));
                }
                match package::digest_package(bp) {
                    Ok(d) if d == r.deployed_digest => {}
                    Ok(_) | Err(_) => {
                        return Err(format!(
                            "{}: snapshot backup repair readback mismatch; preserved at {} and {}",
                            r.extension_id,
                            quarantine.display(),
                            bp.display()
                        ));
                    }
                }
                cleanup_quarantine_verified(home, &quarantine, &initial_digest);
                set_repair_state(conn, None, false, None)?;
            }
            SnapshotState::Valid => {}
        }
    }
    Ok(())
}

fn restore_disabled_missing_target(
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
) -> Result<(), String> {
    let target = Path::new(&r.target_key);
    if target_digest(target)?.is_some() {
        return Err(format!(
            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target unexpectedly present during missing-target restore; preserved",
            r.extension_id
        ));
    }
    let cur = dao::get_deployment_conn(conn, &r.extension_id).map_err(|e| e.to_string())?;
    match cur {
        Some(c) => {
            if c.scope != r.scope
                || c.target_key != r.target_key
                || c.deployed_digest != r.deployed_digest
                || c.revision != r.revision
            {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: deployment differs during missing-target restore; preserved",
                    r.extension_id
                ));
            }
            restore_assignment_snapshot(conn, r)
        }
        None => {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| format!("missing-target ledger restore tx failed: {e}"))?;
            let rec = dao::DeploymentRecord {
                extension_id: r.extension_id.clone(),
                scope: r.scope.clone(),
                target_key: r.target_key.clone(),
                source_digest: r.source_digest.clone(),
                deployed_digest: r.deployed_digest.clone(),
                revision: r.revision,
            };
            dao::upsert_deployment_tx(&tx, &rec).map_err(|e| e.to_string())?;
            let updated = tx
                .execute(
                    "UPDATE extension_assignments
                     SET enabled = ?2, link_status = ?3
                     WHERE extension_id = ?1 AND agent_tool_id = 'antigravity'",
                    rusqlite::params![
                        r.extension_id,
                        r.assignment_enabled as i64,
                        r.assignment_link_status
                    ],
                )
                .map_err(|e| e.to_string())?;
            if updated != 1 {
                return Err(format!(
                    "{}: assignment row missing during missing-target restore; preserved",
                    r.extension_id
                ));
            }
            tx.commit().map_err(|e| e.to_string())
        }
    }
}

fn verify_disabled_rollback_final_states(
    home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
) -> Result<(), String> {
    for r in records {
        let cur = dao::get_deployment_conn(conn, &r.extension_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: deployment missing before rollback commit; preserved",
                    r.extension_id
                )
            })?;
        let actual = target_digest(Path::new(&r.target_key))?;
        let (enabled, status) = assignment_snapshot(conn, &r.extension_id)?;
        let state_ok = cur.scope == r.scope
            && cur.target_key == r.target_key
            && cur.deployed_digest == r.deployed_digest
            && enabled == r.assignment_enabled
            && status == r.assignment_link_status;
        if !state_ok {
            return Err(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored state mismatch before rollback commit; snapshot preserved",
                r.extension_id
            ));
        }
        let action =
            dao::get_enable_action_conn(conn, &r.extension_id).map_err(|e| e.to_string())?;
        match actual.as_deref() {
            None if r.target_missing_before => {
                if cur.revision != r.revision {
                    return Err(format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored missing state mismatch before rollback commit; snapshot preserved",
                        r.extension_id
                    ));
                }
            }
            None => {
                // 保留用户删除现场的未触碰项：必须无本批次动作证明且持久部署身份仍可用。
                let persisted = dao::get_deployment_identity_conn(conn, &r.extension_id)
                    .map_err(|e| e.to_string())?
                    .filter(|v| deploy::identity_format_valid(v))
                    .ok_or_else(|| {
                        format!(
                            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: persisted deployment identity unavailable during rollback commit; preserved",
                            r.extension_id
                        )
                    })?;
                let _ = persisted;
                if cur.revision != r.revision || action.is_some() {
                    return Err(format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: missing target rollback state changed; snapshot preserved",
                        r.extension_id
                    ));
                }
            }
            Some(d) if d == r.deployed_digest.as_str() => {
                if action.is_some() {
                    verify_enable_action_applied(home, conn, r)?;
                } else {
                    if cur.revision != r.revision {
                        return Err(format!(
                            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: untouched deployment revision changed; snapshot preserved",
                            r.extension_id
                        ));
                    }
                    let persisted = dao::get_deployment_identity_conn(conn, &r.extension_id)
                        .map_err(|e| e.to_string())?
                        .filter(|v| deploy::identity_format_valid(v))
                        .ok_or_else(|| {
                            format!(
                                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: persisted deployment identity unavailable during rollback commit; preserved",
                                r.extension_id
                            )
                        })?;
                    if deploy::target_fs_identity(Path::new(&r.target_key)).as_deref()
                        != Some(persisted.as_str())
                    {
                        return Err(format!(
                            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target identity mismatch during rollback commit; external replacement preserved",
                            r.extension_id
                        ));
                    }
                }
            }
            Some(_) => {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored state mismatch before rollback commit; snapshot preserved",
                    r.extension_id
                ));
            }
        }
    }
    Ok(())
}

fn cleanup_toggle_safety(home: &Path, safety: &ToggleSafetyBackups) -> Vec<String> {
    let mut errs = Vec::new();
    if !deploy::managed_work_path(home, &safety.root) || safety.root.is_symlink() {
        return vec![format!(
            "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}: safety root unsafe; preserved",
            safety.root.display()
        )];
    }
    for (ext_id, path, digest) in &safety.entries {
        if !path.starts_with(&safety.root)
            || !deploy::managed_work_path(home, path)
            || path.is_symlink()
            || !path.is_dir()
        {
            errs.push(format!(
                "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}: safety entry changed/unsafe; preserved",
                path.display()
            ));
            continue;
        }
        if package::digest_package(path).ok().as_deref() != Some(digest.as_str()) {
            errs.push(format!(
                "{}: ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: safety entry digest mismatch; preserved",
                ext_id
            ));
            continue;
        }
        if let Err(e) = std::fs::remove_dir_all(path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                errs.push(format!(
                    "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}: {e}",
                    path.display()
                ));
            }
        }
    }
    if safety.root.exists() {
        if let Err(e) = std::fs::remove_dir(&safety.root) {
            if e.kind() != std::io::ErrorKind::NotFound {
                errs.push(format!(
                    "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}: {e}; preserved",
                    safety.root.display()
                ));
            }
        }
    }
    errs
}

/// 将快照中已恢复的项退回禁用状态（不删除快照/备份，失败保留现场）。
/// 只撤销有本批次动作身份证明的目标；外部重新出现或身份不符的内容保留并报告冲突。
fn rollback_enable_restored(
    home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
    safety: &ToggleSafetyBackups,
) -> Vec<String> {
    let mut errors = Vec::new();
    for r in records.iter().rev() {
        let target = PathBuf::from(&r.target_key);
        let target_d = match target_digest(&target) {
            Ok(v) => v,
            Err(e) => {
                errors.push(format!("{}: {e}", r.extension_id));
                break;
            }
        };
        let cur = match dao::get_deployment_conn(conn, &r.extension_id) {
            Ok(v) => v,
            Err(e) => {
                errors.push(format!("{}: {e}", r.extension_id));
                break;
            }
        };
        let action = match dao::get_enable_action_conn(conn, &r.extension_id) {
            Ok(v) => v,
            Err(e) => {
                errors.push(format!("{}: {e}", r.extension_id));
                break;
            }
        };
        let Some(act) = action else {
            if cur.is_none() && target_d.is_none() {
                continue;
            }
            errors.push(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restored state has no enable-batch ownership proof; preserved",
                r.extension_id
            ));
            break;
        };
        if act.phase != "applied" || act.target_identity.is_empty() {
            if cur.is_none() && target_d.is_none() {
                let _ = dao::delete_enable_action_conn(conn, &r.extension_id);
                continue;
            }
            errors.push(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: enable action incomplete ownership proof; preserved",
                r.extension_id
            ));
            break;
        }
        if act.scope != r.scope
            || act.target_key != r.target_key
            || act.deployed_digest != r.deployed_digest
        {
            errors.push(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: enable action does not match disabled snapshot; preserved",
                r.extension_id
            ));
            break;
        }
        match &cur {
            Some(cur)
                if cur.scope == act.scope
                    && cur.target_key == act.target_key
                    && cur.deployed_digest == act.deployed_digest
                    && cur.revision == act.revision => {}
            Some(_) => {
                errors.push(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: unexpected deployment during enable rollback; preserved",
                    r.extension_id
                ));
                break;
            }
            None => {
                if target_d.is_some() {
                    errors.push(format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target exists without enable deployment; preserved",
                        r.extension_id
                    ));
                    break;
                }
                // 账本与目标均不在：动作未产生残留，仅清理动作记录
                if let Err(e) = dao::delete_enable_action_conn(conn, &r.extension_id) {
                    errors.push(format!("{}: {e}", r.extension_id));
                    break;
                }
                continue;
            }
        }
        if let Some(actual) = &target_d {
            if actual != &act.deployed_digest {
                errors.push(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target externally modified during enable rollback; preserved",
                    r.extension_id
                ));
                break;
            }
            if deploy::target_fs_identity(&target).as_deref() != Some(act.target_identity.as_str())
            {
                errors.push(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target identity changed externally during enable rollback; preserved",
                    r.extension_id
                ));
                break;
            }
        }
        if let Err(e) =
            ensure_snapshot_backups_with_safety(home, conn, std::slice::from_ref(r), safety)
        {
            errors.push(e);
            break;
        }
        #[cfg(test)]
        run_toggle_before_undeploy_hook(&r.extension_id);
        let undeploy_res = if target_d.is_some() {
            deploy::undeploy_skill_with_identity(home, conn, &r.extension_id, &act.target_identity)
        } else {
            deploy::undeploy_skill_with_missing_prestate(home, conn, &r.extension_id)
        };
        if let Err(e) = undeploy_res {
            errors.push(format!("{}: {e}", r.extension_id));
            break;
        }
        if let Err(e) = dao::delete_enable_action_conn(conn, &r.extension_id) {
            errors.push(format!("{}: {e}", r.extension_id));
            break;
        }
    }
    errors
}

/// 启用失败/中断回滚：把已恢复项退回禁用状态，保留禁用快照供重试。
fn finish_enable_rollback_engine(home: &Path, conn: &Connection) -> Vec<String> {
    let recovery_errors = recover_deploy_ops_before_toggle(home, conn);
    if !recovery_errors.is_empty() {
        return recovery_errors;
    }
    let records = match dao::list_disabled_deployments_conn(conn) {
        Ok(r) => r,
        Err(e) => return vec![e.to_string()],
    };
    let safety = match open_or_create_toggle_safety_backups(home, conn, &records, "enable-rollback")
    {
        Ok(s) => s,
        Err(e) => return vec![e],
    };
    if let Err(e) = ensure_snapshot_backups_with_safety(home, conn, &records, &safety) {
        return vec![e];
    }
    if let Err(e) = validate_disabled_sources(home, &records) {
        return vec![e];
    }
    let mut errors = rollback_enable_restored(home, conn, &records, &safety);
    if errors.is_empty() {
        #[cfg(test)]
        run_toggle_before_finish_hook();
        let final_check = ensure_snapshot_backups_with_safety(home, conn, &records, &safety)
            .and_then(|_| validate_disabled_sources(home, &records))
            .and_then(|_| verify_disabled_removed_states(home, conn, &records));
        if let Err(e) = final_check {
            errors.push(e);
        }
    }
    if errors.is_empty() {
        if let Err(e) = finish_toggle_tx(conn, false, false) {
            errors.push(e);
        } else {
            errors.extend(cleanup_toggle_safety(home, &safety));
        }
    } else if let Err(e) = set_toggle_job_phase(conn, true, "rollback") {
        errors.push(e);
    }
    errors
}

/// 禁用失败/中断回滚：按快照把全部项恢复到启用前状态，再清快照与批次。
fn finish_disable_rollback_engine(home: &Path, conn: &Connection) -> Vec<String> {
    let recovery_errors = recover_deploy_ops_before_toggle(home, conn);
    if !recovery_errors.is_empty() {
        return recovery_errors;
    }
    let records = match dao::list_disabled_deployments_conn(conn) {
        Ok(r) => r,
        Err(e) => return vec![e.to_string()],
    };
    let safety =
        match open_or_create_toggle_safety_backups(home, conn, &records, "disable-rollback") {
            Ok(s) => s,
            Err(e) => return vec![e],
        };
    if let Err(e) = ensure_snapshot_backups_with_safety(home, conn, &records, &safety) {
        return vec![e];
    }
    if let Err(e) = validate_disabled_sources(home, &records) {
        return vec![e];
    }
    let mut errors = Vec::new();
    for r in &records {
        if r.target_missing_before {
            if let Err(e) = restore_disabled_missing_target(conn, r) {
                errors.push(format!("{}: {e}", r.extension_id));
                break;
            }
            continue;
        }
        let preserve_missing = match dao::get_deployment_conn(conn, &r.extension_id) {
            Ok(Some(cur)) => {
                cur.scope == r.scope
                    && cur.target_key == r.target_key
                    && cur.deployed_digest == r.deployed_digest
                    && cur.revision == r.revision
                    && matches!(target_digest(Path::new(&r.target_key)), Ok(None))
            }
            _ => false,
        };
        if preserve_missing {
            // 禁用过程中目标被外部删除：恢复启用前账本/分配但保留缺失现场，不自动重建目标。
            if let Err(e) = restore_assignment_snapshot(conn, r) {
                errors.push(format!("{}: {e}", r.extension_id));
                break;
            }
            continue;
        }
        let action_exists = match dao::get_enable_action_conn(conn, &r.extension_id) {
            Ok(v) => v.is_some(),
            Err(e) => {
                errors.push(format!("{}: {e}", r.extension_id));
                break;
            }
        };
        match classify_enable_record(home, conn, r) {
            Ok(state) => {
                // 本批次实际重新部署项（NeedRestore/NeedRedeploy 或已有动作记录）必须做归属身份校验；
                // 仅未触碰且已有健康部署的 Done 项跳过新建动作。
                let require_ownership = action_exists || !matches!(state, EnableState::Done);
                if let Err(e) = apply_enable_state_checked(home, conn, r, state, require_ownership)
                {
                    errors.push(format!("{}: {e}", r.extension_id));
                    break;
                }
            }
            Err(e) => {
                errors.push(format!("{}: {e}", r.extension_id));
                break;
            }
        }
    }
    if errors.is_empty() {
        #[cfg(test)]
        run_toggle_before_finish_hook();
        let final_check = ensure_snapshot_backups_with_safety(home, conn, &records, &safety)
            .and_then(|_| validate_disabled_sources(home, &records))
            .and_then(|_| verify_disabled_rollback_final_states(home, conn, &records));
        if let Err(e) = final_check {
            errors.push(e);
            if let Err(pe) = set_toggle_job_phase(conn, false, "rollback") {
                errors.push(format!(
                    "rollback phase persist failed: {pe}; preserved without further file writes"
                ));
            }
            return errors;
        }
        match finish_toggle_tx(conn, true, true) {
            Ok(()) => {
                errors.extend(cleanup_disabled_backups(home, &records));
                errors.extend(cleanup_toggle_safety(home, &safety));
            }
            Err(e) => errors.push(e),
        }
    } else if let Err(e) = set_toggle_job_phase(conn, false, "rollback") {
        errors.push(e);
    }
    errors
}

fn undeploy_snapshot_record(
    home: &Path,
    conn: &Connection,
    r: &dao::DisabledDeploymentRecord,
) -> Result<(), String> {
    let target = PathBuf::from(&r.target_key);
    let target_d = target_digest(&target)?;
    let cur = dao::get_deployment_conn(conn, &r.extension_id).map_err(|e| e.to_string())?;
    match cur {
        Some(cur) => {
            if cur.scope != r.scope
                || cur.target_key != r.target_key
                || cur.deployed_digest != r.deployed_digest
            {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: deployment changed since disable snapshot; preserved"
                        .into(),
                );
            }
            if let Some(actual) = &target_d {
                if actual != &r.deployed_digest {
                    return Err(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: target externally modified during disable; preserved"
                            .into(),
                    );
                }
            }
            let undeploy_res = if r.target_missing_before {
                deploy::undeploy_skill_with_missing_prestate(home, conn, &r.extension_id)
            } else {
                deploy::undeploy_skill_require_present(home, conn, &r.extension_id)
            };
            undeploy_res.map(|_| ()).map_err(|e| e.to_string())
        }
        None => {
            if target_d.is_some() {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: target exists without deployment during disable; preserved"
                        .into(),
                );
            }
            Ok(())
        }
    }
}

fn disable_from_snapshot(
    home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
) -> Vec<String> {
    let recovery_errors = recover_deploy_ops_before_toggle(home, conn);
    if !recovery_errors.is_empty() {
        return recovery_errors;
    }
    let safety = match open_or_create_toggle_safety_backups(home, conn, records, "disable") {
        Ok(s) => s,
        Err(e) => return vec![e],
    };
    if let Err(e) = ensure_snapshot_backups_with_safety(home, conn, records, &safety) {
        return vec![e];
    }
    if let Err(e) = validate_disabled_sources(home, records) {
        return vec![e];
    }
    let mut errors = Vec::new();
    for r in records {
        if let Err(e) =
            ensure_snapshot_backups_with_safety(home, conn, std::slice::from_ref(r), &safety)
        {
            errors.push(e);
            break;
        }
        #[cfg(test)]
        run_toggle_before_undeploy_hook(&r.extension_id);
        if let Err(e) = undeploy_snapshot_record(home, conn, r) {
            errors.push(format!("{}: {e}", r.extension_id));
            break;
        }
    }
    if errors.is_empty() {
        let final_check = ensure_snapshot_backups_with_safety(home, conn, records, &safety)
            .and_then(|_| {
                validate_disabled_sources(home, records)
                    .and_then(|_| verify_disabled_removed_states(home, conn, records))
            });
        if let Err(e) = final_check {
            errors.push(e);
            if let Err(pe) = set_toggle_job_phase(conn, false, "rollback") {
                errors.push(format!(
                    "rollback phase persist failed: {pe}; preserved without further file writes"
                ));
                return errors;
            }
            // 不重复自动修复冲突对象；保留安全副本与现场，后续恢复依据持久化冲突标志停止。
            let rollback_errors = finish_disable_rollback_engine(home, conn);
            errors.extend(rollback_errors);
            return errors;
        }
        if let Err(e) = finish_toggle_tx(conn, false, false) {
            errors.push(e);
        } else {
            errors.extend(cleanup_toggle_safety(home, &safety));
        }
        return errors;
    }
    // 显式失败：先持久化 rollback 阶段，再回退已撤销项；阶段落库失败立即停止文件操作。
    if let Err(e) = set_toggle_job_phase(conn, false, "rollback") {
        errors.push(format!(
            "rollback phase persist failed: {e}; preserved without further file writes"
        ));
        return errors;
    }
    let rollback_errors = finish_disable_rollback_engine(home, conn);
    errors.extend(rollback_errors);
    errors
}

/// 从独立快照恢复以启用工具；job_exists=true 表示续办既有启用批次。
fn enable_from_records(
    home: &Path,
    conn: &Connection,
    records: &[dao::DisabledDeploymentRecord],
    job_exists: bool,
) -> Vec<String> {
    let recovery_errors = recover_deploy_ops_before_toggle(home, conn);
    if !recovery_errors.is_empty() {
        return recovery_errors;
    }
    let mut states: Vec<Option<EnableState>> = Vec::with_capacity(records.len());
    let mut pre_errors = Vec::new();
    for r in records {
        match classify_enable_record(home, conn, r) {
            Ok(state) => states.push(Some(state)),
            Err(e) => {
                pre_errors.push(format!("{}: {e}", r.extension_id));
                states.push(None);
            }
        }
    }
    if !pre_errors.is_empty() {
        return pre_errors;
    }
    if !job_exists {
        let tx = match conn.unchecked_transaction() {
            Ok(t) => t,
            Err(e) => return vec![format!("toggle job transaction failed: {e}")],
        };
        if let Err(e) = dao::save_toggle_job_conn(&tx, true, "enabling") {
            return vec![e.to_string()];
        }
        if let Err(e) = tx.commit() {
            return vec![format!("toggle job commit failed: {e}")];
        }
    }
    let mut errors = Vec::new();
    for (r, state) in records.iter().zip(states.into_iter()) {
        let Some(state) = state else { continue };
        if let Err(e) = apply_enable_state_checked(home, conn, r, state, true) {
            errors.push(format!("{}: {e}", r.extension_id));
            break;
        }
    }
    if errors.is_empty() {
        #[cfg(test)]
        run_toggle_before_finish_hook();
        let final_check = validate_disabled_sources(home, records)
            .and_then(|_| verify_disabled_final_states(home, conn, records));
        if let Err(e) = final_check {
            return vec![format!("{e}; toggle snapshot and backups preserved")];
        }
        match finish_toggle_tx(conn, true, true) {
            Ok(()) => cleanup_disabled_backups(home, records),
            Err(e) => vec![e],
        }
    } else {
        // MA-2/M-2：先持久化 rollback，再经统一回退编排（先恢复底层操作日志）撤回已恢复项。
        if let Err(e) = set_toggle_job_phase(conn, true, "rollback") {
            errors.push(format!(
                "rollback phase persist failed: {e}; preserved without further file writes"
            ));
            return errors;
        }
        errors.extend(finish_enable_rollback_engine(home, conn));
        errors
    }
}

/// 启动/显式恢复未完成工具启停批次：按持久化目标与阶段续办或回退。
pub fn recover_toggle_job_engine(
    home: &Path,
    conn: &Connection,
    enforce_write_gate: bool,
) -> Vec<String> {
    let job = match dao::get_toggle_job_conn(conn) {
        Ok(Some(j)) => j,
        Ok(None) => return Vec::new(),
        Err(e) => return vec![e.to_string()],
    };
    let preset_errors = toggle_preset_guard(conn);
    if !preset_errors.is_empty() {
        return preset_errors;
    }
    if enforce_write_gate && !super::skill_write_enabled() {
        return vec![format!(
            "ANTIGRAVITY_TOOL_TOGGLE_PENDING: unfinished tool toggle (phase {}) requires writes; preserving",
            job.phase
        )];
    }
    let recovery_errors = recover_deploy_ops_before_toggle(home, conn);
    if !recovery_errors.is_empty() {
        return recovery_errors;
    }
    if job.target_enabled {
        if job.phase == "rollback" {
            finish_enable_rollback_engine(home, conn)
        } else {
            let records = match dao::list_disabled_deployments_conn(conn) {
                Ok(r) => r,
                Err(e) => return vec![e.to_string()],
            };
            enable_from_records(home, conn, &records, true)
        }
    } else if job.phase == "rollback" {
        finish_disable_rollback_engine(home, conn)
    } else {
        let records = match dao::list_disabled_deployments_conn(conn) {
            Ok(r) => r,
            Err(e) => return vec![e.to_string()],
        };
        disable_from_snapshot(home, conn, &records)
    }
}

/// 工具禁用：完整快照 + 批次状态先同事务落库，再按快照撤销；
/// 失败回滚恢复启用前状态；中断由启动/重试按批次续办，禁止覆盖完整快照。
pub fn disable_all_deployments_engine(
    home: &Path,
    conn: &Connection,
    enforce_write_gate: bool,
) -> Vec<String> {
    let preset_errors = toggle_preset_guard(conn);
    if !preset_errors.is_empty() {
        return preset_errors;
    }
    if enforce_write_gate && !super::skill_write_enabled() {
        let has_job = match dao::get_toggle_job_conn(conn) {
            Ok(v) => v.is_some(),
            Err(e) => return vec![e.to_string()],
        };
        let has_snapshot = match dao::list_disabled_deployments_conn(conn) {
            Ok(r) => !r.is_empty(),
            Err(e) => return vec![e.to_string()],
        };
        let has_deps = match dao::list_deployments_conn(conn) {
            Ok(d) => !d.is_empty(),
            Err(e) => return vec![e.to_string()],
        };
        if has_job || has_snapshot || has_deps {
            return vec![
                "ANTIGRAVITY_SKILL_WRITE_DISABLED: tool disable requires skill writes on this platform; preserved"
                    .into(),
            ];
        }
        return match finish_toggle_tx(conn, false, false) {
            Ok(()) => Vec::new(),
            Err(e) => vec![e],
        };
    }
    let recovery_errors = recover_deploy_ops_before_toggle(home, conn);
    if !recovery_errors.is_empty() {
        return recovery_errors;
    }
    let existing_job = match dao::get_toggle_job_conn(conn) {
        Ok(v) => v,
        Err(e) => return vec![e.to_string()],
    };
    if let Some(job) = existing_job {
        if !job.target_enabled && job.phase != "rollback" {
            let records = match dao::list_disabled_deployments_conn(conn) {
                Ok(r) => r,
                Err(e) => return vec![e.to_string()],
            };
            return disable_from_snapshot(home, conn, &records);
        }
        // 其它未完成批次（回滚/启用）先按持久化状态收尾，再继续本次禁用。
        let errs = recover_toggle_job_engine(home, conn, false);
        if !errs.is_empty() {
            return errs;
        }
    }
    let deps = match dao::list_deployments_conn(conn) {
        Ok(d) => d,
        Err(e) => return vec![e.to_string()],
    };
    let existing_snapshot = match dao::list_disabled_deployments_conn(conn) {
        Ok(v) => v,
        Err(e) => return vec![e.to_string()],
    };
    if !existing_snapshot.is_empty() && !deps.is_empty() {
        return vec![
            "ANTIGRAVITY_DEPLOY_CONFLICT: existing disabled snapshot preserved; resolve toggle state first"
                .into(),
        ];
    }
    if deps.is_empty() {
        return match finish_toggle_tx(conn, false, false) {
            Ok(()) => Vec::new(),
            Err(e) => vec![e],
        };
    }
    let mut pre_errors = Vec::new();
    for d in &deps {
        let target = PathBuf::from(&d.target_key);
        match target_digest(&target) {
            Ok(None) => {
                let name = d.extension_id.strip_prefix("skill-").unwrap_or("");
                let repo = home_skills(home).join(name);
                if package::digest_package(&repo).ok().as_deref()
                    != Some(d.deployed_digest.as_str())
                {
                    pre_errors.push(format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target missing and original version source unavailable; preserving",
                        d.extension_id
                    ));
                }
            }
            Ok(Some(actual)) if actual == d.deployed_digest => {}
            Ok(Some(_)) => pre_errors.push(format!(
                "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target externally modified; preserving",
                d.extension_id
            )),
            Err(e) => pre_errors.push(format!("{}: {e}", d.extension_id)),
        }
    }
    if !pre_errors.is_empty() {
        return pre_errors;
    }
    let backup_dir = disable_backup_dir(home);
    let mut records: Vec<dao::DisabledDeploymentRecord> = Vec::new();
    for d in &deps {
        let target = PathBuf::from(&d.target_key);
        let target_d = match target_digest(&target) {
            Ok(v) => v,
            Err(e) => {
                let mut msgs = vec![format!("{}: {e}", d.extension_id)];
                if let Some(c) = cleanup_owned_dir(home, &backup_dir) {
                    msgs.push(c);
                }
                return msgs;
            }
        };
        let target_was_missing = target_d.is_none();
        let backup_path = match target_d {
            Some(actual) if actual == d.deployed_digest => {
                let dest = backup_dir.join(super::fs_token("dep", &d.extension_id));
                let res = (|| -> Result<(), String> {
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    package::copy_package(&target, &dest)?;
                    if package::digest_package(&dest).ok().as_deref()
                        != Some(d.deployed_digest.as_str())
                    {
                        return Err(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: backup digest mismatch; preserved".into(),
                        );
                    }
                    Ok(())
                })();
                if let Err(e) = res {
                    let mut msgs = vec![format!("{}: {e}", d.extension_id)];
                    if let Some(c) = cleanup_owned_dir(home, &backup_dir) {
                        msgs.push(c);
                    }
                    return msgs;
                }
                Some(dest.to_string_lossy().to_string())
            }
            Some(_) => {
                let mut msgs = vec![format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target changed during disable backup; preserved",
                    d.extension_id
                )];
                if let Some(c) = cleanup_owned_dir(home, &backup_dir) {
                    msgs.push(c);
                }
                return msgs;
            }
            None => {
                // 目标缺失但仓库仍保留原部署版本：从仓库制作独立备份，防止后续覆盖安装丢失唯一副本。
                let name = d.extension_id.strip_prefix("skill-").unwrap_or("");
                let repo = home_skills(home).join(name);
                let dest = backup_dir.join(super::fs_token("dep", &d.extension_id));
                let res = (|| -> Result<(), String> {
                    if package::digest_package(&repo).ok().as_deref()
                        != Some(d.deployed_digest.as_str())
                    {
                        return Err(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: target missing and repo source unavailable; preserved"
                                .into(),
                        );
                    }
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    package::copy_package(&repo, &dest)?;
                    if package::digest_package(&dest).ok().as_deref()
                        != Some(d.deployed_digest.as_str())
                    {
                        return Err(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: independent backup digest mismatch; preserved"
                                .into(),
                        );
                    }
                    Ok(())
                })();
                if let Err(e) = res {
                    let mut msgs = vec![format!("{}: {e}", d.extension_id)];
                    if let Some(c) = cleanup_owned_dir(home, &backup_dir) {
                        msgs.push(c);
                    }
                    return msgs;
                }
                Some(dest.to_string_lossy().to_string())
            }
        };
        let (enabled, link_status) = match assignment_snapshot(conn, &d.extension_id) {
            Ok(v) => v,
            Err(e) => {
                let mut msgs = vec![format!("{}: {e}", d.extension_id)];
                if let Some(c) = cleanup_owned_dir(home, &backup_dir) {
                    msgs.push(c);
                }
                return msgs;
            }
        };
        records.push(dao::DisabledDeploymentRecord {
            extension_id: d.extension_id.clone(),
            scope: d.scope.clone(),
            target_key: d.target_key.clone(),
            source_digest: d.source_digest.clone(),
            deployed_digest: d.deployed_digest.clone(),
            revision: d.revision,
            assignment_enabled: enabled,
            assignment_link_status: link_status,
            backup_path,
            target_missing_before: target_was_missing,
        });
    }
    let fail_with_cleanup = |msg: String| -> Vec<String> {
        let mut msgs = vec![msg];
        if let Some(c) = cleanup_owned_dir(home, &backup_dir) {
            msgs.push(c);
        }
        msgs
    };
    let tx = match conn.unchecked_transaction() {
        Ok(t) => t,
        Err(e) => return fail_with_cleanup(e.to_string()),
    };
    if let Err(e) = dao::replace_disabled_deployments_tx(&tx, &records) {
        return fail_with_cleanup(e.to_string());
    }
    if let Err(e) = dao::save_toggle_job_conn(&tx, false, "disabling") {
        return fail_with_cleanup(e.to_string());
    }
    if let Err(e) = tx.commit() {
        return fail_with_cleanup(e.to_string());
    }
    disable_from_snapshot(home, conn, &records)
}

pub fn disable_all_deployments(home: &Path, conn: &Connection) -> Vec<String> {
    disable_all_deployments_engine(home, conn, true)
}

/// 工具重新启用：校验快照/摘要/作用域/目标/分配后幂等恢复；中断续办，最终开关与收尾同事务。
pub fn rebuild_all_deployments_engine(
    home: &Path,
    conn: &Connection,
    enforce_write_gate: bool,
) -> Vec<String> {
    let preset_errors = toggle_preset_guard(conn);
    if !preset_errors.is_empty() {
        return preset_errors;
    }
    if enforce_write_gate && !super::skill_write_enabled() {
        let has_job = match dao::get_toggle_job_conn(conn) {
            Ok(v) => v.is_some(),
            Err(e) => return vec![e.to_string()],
        };
        let has_snapshot = match dao::list_disabled_deployments_conn(conn) {
            Ok(r) => !r.is_empty(),
            Err(e) => return vec![e.to_string()],
        };
        if has_job || has_snapshot {
            return vec![
                "ANTIGRAVITY_SKILL_WRITE_DISABLED: tool enable requires skill writes on this platform; preserved"
                    .into(),
            ];
        }
        return match finish_toggle_tx(conn, true, false) {
            Ok(()) => Vec::new(),
            Err(e) => vec![e],
        };
    }
    let recovery_errors = recover_deploy_ops_before_toggle(home, conn);
    if !recovery_errors.is_empty() {
        return recovery_errors;
    }
    let existing_job = match dao::get_toggle_job_conn(conn) {
        Ok(v) => v,
        Err(e) => return vec![e.to_string()],
    };
    if let Some(job) = existing_job {
        if job.target_enabled {
            if job.phase == "rollback" {
                let errs = finish_enable_rollback_engine(home, conn);
                if !errs.is_empty() {
                    return errs;
                }
            } else {
                let records = match dao::list_disabled_deployments_conn(conn) {
                    Ok(r) => r,
                    Err(e) => return vec![e.to_string()],
                };
                return enable_from_records(home, conn, &records, true);
            }
        } else {
            // 未完成禁用批次与启用目标一致：先持久化 rollback 阶段，再按快照回退到启用前状态。
            if job.phase != "rollback" {
                if let Err(e) = set_toggle_job_phase(conn, false, "rollback") {
                    return vec![format!(
                        "rollback phase persist failed: {e}; preserved without further file writes"
                    )];
                }
            }
            let errs = finish_disable_rollback_engine(home, conn);
            if !errs.is_empty() {
                return errs;
            }
        }
    }
    let records = match dao::list_disabled_deployments_conn(conn) {
        Ok(r) => r,
        Err(e) => return vec![e.to_string()],
    };
    enable_from_records(home, conn, &records, false)
}

pub fn rebuild_all_deployments(home: &Path, conn: &Connection) -> Vec<String> {
    rebuild_all_deployments_engine(home, conn, true)
}

/// 启动/重扫：真实接入未完成事务恢复（写入许可时）并回报部署差异；不自动重建。
pub fn scan_deployments_report(
    home: &Path,
    conn: &Connection,
    allow_recovery: bool,
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let skill_gate_open = super::skill_write_enabled();
    if allow_recovery && skill_gate_open {
        match deploy::recover_ops(home, conn) {
            Ok(msgs) => out.extend(msgs),
            Err(e) => out.push(e.to_string()),
        }
    } else {
        for op in dao::list_operations_conn(conn).map_err(|e| e.to_string())? {
            out.push(format!(
                "{}: uncommitted deployment operation needs recovery (writes closed)",
                op.extension_id
            ));
        }
    }
    let unfinished_skill = super::preset::unfinished_preset_has_skill(conn)?;
    if allow_recovery && (skill_gate_open || !unfinished_skill) {
        match super::preset::recover_unfinished_preset_engine(home, conn) {
            Ok(msgs) => out.extend(msgs),
            Err(e) => out.push(e.to_string()),
        }
    } else if let Ok(rows) = dao::list_all_preset_progress_conn(conn, "antigravity") {
        let pending = rows
            .iter()
            .filter(|r| matches!(r.phase.as_str(), "prepared" | "applied" | "rollback_failed"))
            .count();
        if pending > 0 {
            out.push(format!(
                "ANTIGRAVITY_DEPLOY_MISSING: {pending} unfinished preset step(s) need recovery (writes closed)"
            ));
        }
    }
    let had_toggle_job = dao::get_toggle_job_conn(conn)
        .map_err(|e| e.to_string())?
        .is_some();
    if had_toggle_job {
        // 启停批次属于一致性收尾，不应因工具当前 disabled（例如启用旁路中断）而跳过恢复。
        let errs = recover_toggle_job_engine(home, conn, !skill_gate_open);
        if errs.is_empty() && skill_gate_open {
            out.push("antigravity: unfinished tool toggle job recovered".into());
        } else {
            out.extend(errs);
        }
    }
    let deps = dao::list_deployments_conn(conn).map_err(|e| e.to_string())?;
    for d in deps {
        let repo_state = d
            .extension_id
            .strip_prefix("skill-")
            .map(|name| repo_source_state(home, name));
        let source_digest = match &repo_state {
            Some(Ok(dig)) => SourceDigest::Present(dig.as_str()),
            Some(Err("missing")) => SourceDigest::Missing,
            Some(Err(_)) => SourceDigest::Unreadable,
            None => SourceDigest::Missing,
        };
        let st = deployment_state(conn, home, &d, source_digest);
        if st.source_missing {
            out.push(format!(
                "ANTIGRAVITY_REPO_SKILL_MISSING: {} repo source missing, target preserved",
                d.extension_id
            ));
        } else if st.source_unreadable {
            out.push(format!(
                "ANTIGRAVITY_REPO_SKILL_UNREADABLE: {} repo source unreadable, target preserved",
                d.extension_id
            ));
        }
        if st.deploy_missing {
            out.push(format!(
                "ANTIGRAVITY_DEPLOY_MISSING: {} target missing, no auto rebuild",
                d.extension_id
            ));
        } else if st.conflict {
            out.push(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: {} {}",
                d.extension_id,
                identity_conflict_message(&st, "preserving state")
            ));
        } else if st.external_modified {
            out.push(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: {} target modified externally, preserving state",
                d.extension_id
            ));
        } else if st.pending_sync {
            out.push(format!(
                "ANTIGRAVITY_DEPLOY_SYNC: {} repo updated, target not synced",
                d.extension_id
            ));
        }
    }
    Ok(out)
}

pub fn startup_check() -> Vec<String> {
    let _guard = lock_skill_mutations();
    let Some(home) = dirs::home_dir() else {
        return vec!["ANTIGRAVITY_NO_HOME: home unavailable for startup check".into()];
    };
    let Ok(conn) = crate::database::connection::DB.lock() else {
        return vec!["ANTIGRAVITY_DB_LOCK_FAIL: database lock failed for startup check".into()];
    };
    let enabled =
        match crate::database::dao::agent_tool::get_tool_enabled_checked_conn(&conn, "antigravity")
        {
            Ok(v) => v,
            Err(e) => return vec![e],
        };
    scan_deployments_report(&home, &conn, enabled).unwrap_or_else(|e| vec![e])
}

pub fn execute_action_prod(action: Action) -> Result<SyncReport, String> {
    let _guard = lock_skill_mutations();
    let home =
        dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME: cannot resolve home".to_string())?;
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL: database lock failed".to_string())?;
    execute_action_engine_locked(&home, &conn, &action, true)
}

pub fn repo_revision(home: &Path, conn: &Connection, name: &str) -> Result<String, String> {
    let id = format!("skill-{name}");
    let digest = source_digest_of_repo(home, name)?;
    current_revision(conn, &id, &digest)
}

pub fn deployed_scope(conn: &Connection, id: &str) -> Option<Scope> {
    dao::get_deployment_conn(conn, id)
        .ok()
        .flatten()
        .and_then(|d| match d.scope.as_str() {
            "shared" => Some(Scope::Shared),
            "cliOnly" => Some(Scope::CliOnly),
            _ => None,
        })
}

pub fn list_repo_sources(home: &Path, conn: &Connection) -> Vec<super::Source> {
    let root = home_skills(home);
    let mut out = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || path.is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            seen.insert(name.clone());
            let id = format!("skill-{name}");
            let rec = dao::get_deployment_conn(conn, &id).ok().flatten();
            let gen = dao::get_generation_conn(conn, &id).unwrap_or(0);
            let digest_res = package::digest_package(&path);
            let (state, revision, managed) = match (&digest_res, &rec) {
                (Ok(digest), Some(r)) => (
                    deployment_state(conn, home, r, SourceDigest::Present(digest)),
                    revision_for_generation(&id, digest, r.revision, gen),
                    true,
                ),
                (Ok(digest), None) => (
                    DeployState::default(),
                    revision_for_generation(&id, digest, 0, gen),
                    false,
                ),
                (Err(_), Some(r)) => (
                    deployment_state(conn, home, r, SourceDigest::Unreadable),
                    revision_for_generation(&id, &r.source_digest, r.revision, gen),
                    true,
                ),
                (Err(_), None) => (
                    DeployState {
                        source_unreadable: true,
                        identity_unverified: false,
                        ..Default::default()
                    },
                    revision_for_generation(&id, "unreadable", 0, gen),
                    false,
                ),
            };
            let scope = rec.as_ref().and_then(|d| match d.scope.as_str() {
                "shared" => Some(Scope::Shared),
                "cliOnly" => Some(Scope::CliOnly),
                _ => None,
            });
            out.push(super::Source {
                id: id.clone(),
                kind: "skill".into(),
                name: name.clone(),
                origin: "repo".into(),
                scope,
                managed,
                conflict: state.conflict,
                revision,
                external_modified: state.external_modified,
                pending_sync: state.pending_sync,
                deploy_missing: state.deploy_missing,
                source_missing: state.source_missing,
                source_unreadable: state.source_unreadable,
                reload_required: state.reload_required,
                description: None,
                origins: vec![super::EntryRef {
                    id: format!("repo:{name}"),
                    label: "repo".into(),
                    path: path.to_string_lossy().to_string(),
                    scope,
                    broken: digest_res.is_err(),
                }],
            });
        }
    }
    // 仓库源缺失的受管部署：仍列出记录（不伪装健康），保留目标。
    if let Ok(deps) = dao::list_deployments_conn(conn) {
        for d in deps {
            let Some(name) = d.extension_id.strip_prefix("skill-") else {
                continue;
            };
            if seen.contains(name) {
                continue;
            }
            let state = deployment_state(conn, home, &d, SourceDigest::Missing);
            let scope = match d.scope.as_str() {
                "shared" => Some(Scope::Shared),
                "cliOnly" => Some(Scope::CliOnly),
                _ => None,
            };
            out.push(super::Source {
                id: d.extension_id.clone(),
                kind: "skill".into(),
                name: name.to_string(),
                origin: "repo".into(),
                scope,
                managed: true,
                conflict: state.conflict,
                revision: revision_for_generation(
                    &d.extension_id,
                    &d.source_digest,
                    d.revision,
                    dao::get_generation_conn(conn, &d.extension_id).unwrap_or(0),
                ),
                external_modified: state.external_modified,
                pending_sync: state.pending_sync,
                deploy_missing: state.deploy_missing,
                source_missing: true,
                source_unreadable: false,
                reload_required: false,
                description: None,
                origins: vec![super::EntryRef {
                    id: format!("repo:{name}"),
                    label: "repo".into(),
                    path: root.join(name).to_string_lossy().to_string(),
                    scope,
                    broken: true,
                }],
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[cfg(test)]
thread_local! {
    static AFTER_DISABLE_REPO_STATE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce(&Path, &str)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_after_disable_repo_state_hook(home: &Path, name: &str) {
    AFTER_DISABLE_REPO_STATE_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().take() {
            f(home, name);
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

    fn make_repo_skill(home: &Path, name: &str, marker: &str) {
        let dir = home.join(".tuvis/skills").join(name);
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\n---\nbody"),
        )
        .unwrap();
        std::fs::write(dir.join("references/probe.txt"), marker).unwrap();
    }

    #[test]
    fn agy_actions_serde_rejects_path_and_missing_scope() {
        assert!(
            serde_json::from_str::<Action>(r#"{"op":"assign","id":"x","revision":"v1"}"#).is_err()
        );
        assert!(serde_json::from_str::<Action>(
            r#"{"op":"assign","id":"x","revision":"v1","scope":"shared"}"#
        )
        .is_ok());
        assert!(serde_json::from_str::<Action>(
            r#"{"op":"sync","id":"x","revision":"v1","path":"/tmp"}"#
        )
        .is_err());
        assert!(serde_json::from_str::<Action>(
            r#"{"op":"assign","id":"x","revision":"v1","scope":"appOnly"}"#
        )
        .is_err());
    }

    #[test]
    fn agy_actions_reject_unknown_op_and_unknown_field() {
        assert!(serde_json::from_str::<Action>(r#"{"op":"delete","id":"x"}"#).is_err());
        assert!(
            serde_json::from_str::<Action>(r#"{"op":"import","id":"x","path":"/tmp"}"#).is_err()
        );
    }

    #[test]
    fn agy_actions_mac_gate_rejects_writes_before_io() {
        let t = tempfile::tempdir().unwrap();
        let conn = mem();
        if !super::super::skill_write_enabled() {
            for action in [
                Action::Assign {
                    id: "skill-x".into(),
                    revision: "v1".into(),
                    scope: Scope::Shared,
                },
                Action::Sync {
                    id: "skill-x".into(),
                    revision: "v1".into(),
                },
                Action::Disable {
                    id: "skill-x".into(),
                    revision: "v1".into(),
                },
                Action::Import {
                    id: "ag-entry:missing".into(),
                },
            ] {
                let err = execute_action(t.path(), &conn, &action).unwrap_err();
                assert!(err.contains("SKILL_WRITE_DISABLED"), "{err}");
            }
            assert!(!t.path().join(".tuvis").exists());
            assert!(!t.path().join(".gemini").exists());
        }
    }

    #[test]
    fn agy_actions_macos_open_write_gate_allows_assign_sync_disable() {
        if !super::super::skill_write_enabled() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";

        // 1) Assign via public execute_action (enforce_write_gate = true)
        let list0 = list_repo_sources(home, &conn);
        let rev0 = list0.iter().find(|s| s.id == id).unwrap().revision.clone();
        let assign_rep = execute_action(
            home,
            &conn,
            &Action::Assign {
                id: id.into(),
                revision: rev0,
                scope: Scope::Shared,
            },
        )
        .unwrap();
        assert!(assign_rep.issues.is_empty(), "{:?}", assign_rep.issues);
        assert!(
            assign_rep.synced.contains(&id.to_string()),
            "{assign_rep:?}"
        );
        let target = Scope::Shared.dir(home).join("pkg-a");
        assert_eq!(
            std::fs::read_to_string(target.join("references/probe.txt")).unwrap(),
            "A1"
        );

        // 2) Update repo and Sync via public execute_action (enforce_write_gate = true)
        make_repo_skill(home, "pkg-a", "A2");
        let list1 = list_repo_sources(home, &conn);
        let item1 = list1.iter().find(|s| s.id == id).unwrap();
        assert!(item1.pending_sync);
        let sync_rep = execute_action(
            home,
            &conn,
            &Action::Sync {
                id: id.into(),
                revision: item1.revision.clone(),
            },
        )
        .unwrap();
        assert!(sync_rep.issues.is_empty(), "{:?}", sync_rep.issues);
        assert!(sync_rep.synced.contains(&id.to_string()), "{sync_rep:?}");
        assert_eq!(
            std::fs::read_to_string(target.join("references/probe.txt")).unwrap(),
            "A2"
        );

        // 3) Disable via public execute_action (enforce_write_gate = true)
        let list2 = list_repo_sources(home, &conn);
        let rev2 = list2.iter().find(|s| s.id == id).unwrap().revision.clone();
        let disable_rep = execute_action(
            home,
            &conn,
            &Action::Disable {
                id: id.into(),
                revision: rev2,
            },
        )
        .unwrap();
        assert!(disable_rep.issues.is_empty(), "{:?}", disable_rep.issues);
        assert!(
            disable_rep.synced.contains(&id.to_string()),
            "{disable_rep:?}"
        );
        assert!(!target.exists());
        assert!(dao::get_deployment_conn(&conn, id).unwrap().is_none());
    }

    #[test]
    fn agy_actions_migration_preserves_external_same_name_in_new_scope() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(
            home,
            &conn,
            id,
            "pkg-a",
            Scope::Shared,
            &home.join(".tuvis/skills/pkg-a"),
            &digest,
        )
        .unwrap();
        let new_target = Scope::CliOnly.dir(home).join("pkg-a");
        std::fs::create_dir_all(&new_target).unwrap();
        std::fs::write(new_target.join("SKILL.md"), "user-external").unwrap();
        let err = deploy_assign(
            home,
            &conn,
            id,
            "pkg-a",
            Scope::CliOnly,
            &home.join(".tuvis/skills/pkg-a"),
            &digest,
        )
        .unwrap_err();
        assert!(err.contains("CONFLICT"), "{err}");
        assert_eq!(
            std::fs::read_to_string(new_target.join("SKILL.md")).unwrap(),
            "user-external"
        );
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "A1"
        );
        assert_eq!(
            dao::get_deployment_conn(&conn, id).unwrap().unwrap().scope,
            "shared"
        );
    }

    #[rustfmt::skip]
    #[test]
    fn agy_actions_revision_validation_and_scope_migration_rollback() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        let id = "skill-pkg-a";
        let rev = current_revision(&conn, id, &digest).unwrap();
        assert!(ensure_revision(&conn, id, &digest, "").is_err());
        assert!(ensure_revision(&conn, id, &digest, "wrong").is_err());
        assert!(ensure_revision(&conn, id, &digest, &rev).is_ok());
        deploy_assign(home, &conn, id, "pkg-a", Scope::Shared, &home.join(".tuvis/skills/pkg-a"), &digest).unwrap();
        assert!(Scope::Shared.dir(home).join("pkg-a").exists());
        let target = Scope::Shared.dir(home).join("pkg-a");
        std::fs::write(target.join("references/probe.txt"), "USER-EDIT").unwrap();
        let err = deploy_assign(home, &conn, id, "pkg-a", Scope::CliOnly, &home.join(".tuvis/skills/pkg-a"), &digest).unwrap_err();
        assert!(err.contains("CONFLICT"), "{err}");
        assert_eq!(std::fs::read_to_string(target.join("references/probe.txt")).unwrap(), "USER-EDIT");
        assert!(!Scope::CliOnly.dir(home).join("pkg-a").exists());
    }

    /// R3 状态矩阵：源/目标变化组合与部署缺失。
    #[test]
    fn agy_actions_r3_state_matrix_and_missing_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";
        let repo = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            id,
            "pkg-a",
            Scope::Shared,
            &repo,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let find = || {
            list_repo_sources(home, &conn)
                .into_iter()
                .find(|s| s.id == id)
                .unwrap()
        };
        let s = find();
        assert!(!s.external_modified && !s.pending_sync && !s.deploy_missing && s.managed);
        assert!(s.reload_required);
        std::fs::write(repo.join("references/probe.txt"), "A2").unwrap();
        let s = find();
        assert!(s.pending_sync && !s.external_modified && !s.conflict);
        let target = Scope::Shared.dir(home).join("pkg-a");
        std::fs::write(target.join("references/probe.txt"), "EXTERNAL").unwrap();
        let s = find();
        assert!(s.external_modified && s.pending_sync && s.conflict);
        let mut rec = dao::get_deployment_conn(&conn, id).unwrap().unwrap();
        rec.source_digest = source_digest_of_repo(home, "pkg-a").unwrap();
        dao::upsert_deployment_tx(&conn, &rec).unwrap();
        let s = find();
        assert!(s.external_modified && !s.pending_sync && !s.conflict);
        std::fs::remove_dir_all(&target).unwrap();
        let s = find();
        assert!(s.deploy_missing && !s.external_modified);
        let _ = super::super::list_resources(home, None).unwrap();
        assert!(!target.exists());
    }

    /// R3：仓库更新触发已分配同步；冲突结构化返回且不覆盖目标。
    #[test]
    fn agy_actions_r3_repo_update_sync_and_structured_conflict() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";
        let repo = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            id,
            "pkg-a",
            Scope::Shared,
            &repo,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        std::fs::write(repo.join("references/probe.txt"), "A2").unwrap();
        let report = sync_assigned_after_repo_update_engine(home, &conn, false);
        assert_eq!(report.synced, vec![id.to_string()]);
        assert!(report.issues.is_empty());
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "A2"
        );
        std::fs::write(
            Scope::Shared.dir(home).join("pkg-a/references/probe.txt"),
            "USER",
        )
        .unwrap();
        std::fs::write(repo.join("references/probe.txt"), "A3").unwrap();
        let report = sync_assigned_after_repo_update_engine(home, &conn, false);
        assert!(report.synced.is_empty());
        assert_eq!(report.issues.len(), 1);
        assert_eq!(
            report.issues[0].state, "conflict",
            "源已更新且目标外改必须归类为双方冲突"
        );
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "USER"
        );
        let scan = scan_deployments_report(home, &conn, false).unwrap();
        assert!(
            scan.iter()
                .any(|m| m.contains("source and target both changed")),
            "独立检查报告必须同样按双方冲突输出: {scan:?}"
        );
    }

    /// R3：启动/重扫扫描实际执行未完成事务恢复并回报差异。
    #[test]
    fn agy_actions_r3_scan_recovers_pending_operation_and_reports_diff() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        let op_id = super::super::fs_token("agop", "op-test");
        let plan = serde_json::json!({
            "kind": "deploy",
            "extensionId": "skill-pkg-a",
            "scope": "shared",
            "target": target.to_string_lossy(),
            "staging": deploy::work_root(home).join("staging").join(&op_id).to_string_lossy(),
            "backup": deploy::work_root(home).join("backup").join(&op_id).to_string_lossy(),
            "targetExisted": false,
            "oldDigest": null,
            "newDigest": digest,
            "revision": 1
        });
        dao::upsert_operation_tx(
            &conn,
            &dao::OperationRecord {
                op_id,
                extension_id: "skill-pkg-a".into(),
                phase: "prepared".into(),
                recovery_json: plan.to_string(),
            },
        )
        .unwrap();
        let report = scan_deployments_report(home, &conn, true).unwrap();
        if super::super::skill_write_enabled() {
            assert!(
                report.iter().any(|m| m.contains("recovery")
                    || m.contains("rolled back")
                    || m.contains("uncommitted")),
                "{report:?}"
            );
            assert!(dao::get_operation_conn(&conn, "skill-pkg-a")
                .unwrap()
                .is_none());
        } else {
            assert!(
                report.iter().any(|m| m.contains("needs recovery")),
                "{report:?}"
            );
            assert!(dao::get_operation_conn(&conn, "skill-pkg-a")
                .unwrap()
                .is_some());
        }
    }
    /// I1：工具禁用保存原内容备份；仓库期间更新后重新启用仍恢复停用前版本与原作用域。
    #[test]
    fn agy_actions_r2_tool_disable_enable_restores_original_backup_not_updated_repo() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";
        let repo = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            id,
            "pkg-a",
            Scope::CliOnly,
            &repo,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!Scope::CliOnly.dir(home).join("pkg-a").exists());
        // 禁用期间仓库更新
        std::fs::write(repo.join("references/probe.txt"), "A2").unwrap();
        let errs = rebuild_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let target = Scope::CliOnly.dir(home).join("pkg-a");
        assert!(target.is_dir());
        assert_eq!(
            std::fs::read_to_string(target.join("references/probe.txt")).unwrap(),
            "A1",
            "重新启用应恢复停用前已保存的原始副本，而不是更新后的仓库版本"
        );
        let rec = dao::get_deployment_conn(&conn, id).unwrap().unwrap();
        assert_eq!(rec.scope, "cliOnly");
    }

    /// R3：仓库源缺失仍列出受管项，标源缺失并保留目标，不伪装为健康。
    #[test]
    fn agy_actions_r3_source_missing_state_preserves_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";
        let repo = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            id,
            "pkg-a",
            Scope::Shared,
            &repo,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        let target_digest_before = package::digest_package(&target).unwrap();
        std::fs::remove_dir_all(&repo).unwrap();
        let src = list_repo_sources(home, &conn)
            .into_iter()
            .find(|s| s.id == id)
            .expect("缺失仓库源仍必须列出受管部署");
        assert!(src.managed);
        assert!(src.source_missing);
        assert!(!src.reload_required);
        assert!(target.is_dir());
        assert_eq!(
            package::digest_package(&target).unwrap(),
            target_digest_before
        );
    }

    /// I5/R3：显式同步重建缺失目标时保留原作用域与账本，直到新部署提交。
    #[test]
    fn agy_actions_r3_explicit_sync_redeploys_missing_target_preserving_scope() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";
        let repo = home.join(".tuvis/skills/pkg-a");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(home, &conn, id, "pkg-a", Scope::CliOnly, &repo, &digest).unwrap();
        let target = Scope::CliOnly.dir(home).join("pkg-a");
        std::fs::remove_dir_all(&target).unwrap();
        let rec = dao::get_deployment_conn(&conn, id).unwrap().unwrap();
        let rev = revision_for(id, &digest, rec.revision);
        let report = execute_action_engine(
            home,
            &conn,
            &Action::Sync {
                id: id.into(),
                revision: rev,
            },
            false,
        )
        .unwrap();
        assert!(report.issues.is_empty(), "{:?}", report.issues);
        assert_eq!(report.synced, vec![id.to_string()]);
        assert!(target.is_dir());
        let rec2 = dao::get_deployment_conn(&conn, id).unwrap().unwrap();
        assert_eq!(rec2.scope, "cliOnly");
        assert_eq!(rec2.revision, rec.revision + 1);
    }

    #[test]
    fn agy_actions_cnew1_disable_resume_keeps_full_snapshot_and_idempotent() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!Scope::Shared.dir(home).join("pkg-a").exists());
        assert!(!Scope::CliOnly.dir(home).join("pkg-b").exists());
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        assert_eq!(snapshot.len(), 2);
        // 模拟中断：工具仍启用、快照完整、A 已撤销而 B 仍在部署中
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        let rec_b = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-b")
            .unwrap();
        let state = classify_enable_record(home, &conn, rec_b).unwrap();
        apply_enable_state(home, &conn, rec_b, state).unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        assert!(Scope::CliOnly.dir(home).join("pkg-b").is_dir());
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!Scope::Shared.dir(home).join("pkg-a").exists());
        assert!(!Scope::CliOnly.dir(home).join("pkg-b").exists());
        let still = dao::list_disabled_deployments_conn(&conn).unwrap();
        assert_eq!(still.len(), 2, "重试不得用残缺部署覆盖完整快照");
        assert!(still.iter().all(|r| r.backup_path.is_some()));
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(!crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_inew5_enable_resume_skips_already_restored_and_completes() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        // 模拟启用中断：批次 enabling 已存在，A 已恢复，B 尚未恢复
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let rec_a = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap();
        let state = classify_enable_record(home, &conn, rec_a).unwrap();
        apply_enable_state(home, &conn, rec_a, state).unwrap();
        dao::save_toggle_job_conn(&conn, true, "enabling").unwrap();
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
        assert!(!Scope::CliOnly.dir(home).join("pkg-b").exists());
        let errs = rebuild_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
        assert!(Scope::CliOnly.dir(home).join("pkg-b").is_dir());
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "A1"
        );
        assert_eq!(
            std::fs::read_to_string(Scope::CliOnly.dir(home).join("pkg-b/references/probe.txt"))
                .unwrap(),
            "B1"
        );
        assert!(dao::list_disabled_deployments_conn(&conn)
            .unwrap()
            .is_empty());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_cnew1_startup_recovery_finishes_disable_rollback_to_enabled() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!Scope::Shared.dir(home).join("pkg-a").exists());
        // 模拟禁用失败后进入 rollback 阶段并退出；启动恢复应还原启用前状态与作用域
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "rollback").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
        assert!(Scope::CliOnly.dir(home).join("pkg-b").is_dir());
        assert_eq!(
            dao::get_deployment_conn(&conn, "skill-pkg-b")
                .unwrap()
                .unwrap()
                .scope,
            "cliOnly"
        );
        assert!(dao::list_disabled_deployments_conn(&conn)
            .unwrap()
            .is_empty());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_b1_toggle_recovery_recovers_pending_deploy_operation_first() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let rec_b = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-b")
            .unwrap();
        // 模拟启用 B 时新包已落位但部署事务尚未提交，进程退出
        let target = PathBuf::from(&rec_b.target_key);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let backup = PathBuf::from(rec_b.backup_path.as_ref().unwrap());
        package::copy_package(&backup, &target).unwrap();
        dao::set_operation_identity_conn(
            &conn,
            "skill-pkg-b",
            &deploy::staging_identity_for_test(&target).unwrap(),
        )
        .unwrap();
        let work = deploy::work_root(home);
        let plan = serde_json::json!({
            "kind": "deploy",
            "extensionId": "skill-pkg-b",
            "scope": "cliOnly",
            "target": target.to_string_lossy(),
            "staging": work.join("staging/op-b").to_string_lossy(),
            "backup": work.join("backup/op-b").to_string_lossy(),
            "targetExisted": false,
            "oldDigest": null,
            "newDigest": rec_b.deployed_digest,
            "oldScope": null,
            "oldTarget": null,
            "oldSourceDigest": null,
            "oldRevision": null,
            "revision": 1,
            "newIdentity": deploy::staging_identity_for_test(&target).unwrap()
        });
        dao::upsert_operation_tx(
            &conn,
            &dao::OperationRecord {
                op_id: "op-b".into(),
                extension_id: "skill-pkg-b".into(),
                phase: "new_placed".into(),
                recovery_json: plan.to_string(),
            },
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, true, "enabling").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(dao::list_operations_conn(&conn).unwrap().is_empty());
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-b")
            .unwrap()
            .is_some());
        assert_eq!(
            package::digest_package(&target).unwrap(),
            rec_b.deployed_digest
        );
        assert!(dao::list_disabled_deployments_conn(&conn)
            .unwrap()
            .is_empty());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_b2_unfinished_preset_blocks_skill_and_toggle_writes() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        let before = package::digest_package(&target).unwrap();
        dao::add_preset_progress_conn(
            &conn,
            "preset-pending",
            "antigravity",
            1,
            "deploy",
            "skill-pkg-a",
            "prepared",
            "{}",
        )
        .unwrap();
        let err = execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: "skill-pkg-a".into(),
                revision: "rev".into(),
            },
            false,
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        assert_eq!(package::digest_package(&target).unwrap(), before);
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(
            errs.iter()
                .any(|e| e.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING")),
            "{errs:?}"
        );
        assert!(dao::list_disabled_deployments_conn(&conn)
            .unwrap()
            .is_empty());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert_eq!(package::digest_package(&target).unwrap(), before);
    }

    #[test]
    fn agy_actions_ma2_enable_rollback_resume_after_first_item_restored() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        // 模拟启用失败后已持久化 rollback，且回滚第一个项后进程退出
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let rec_a = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap();
        let state = classify_enable_record(home, &conn, rec_a).unwrap();
        apply_enable_state(home, &conn, rec_a, state).unwrap();
        dao::save_toggle_job_conn(&conn, true, "rollback").unwrap();
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!Scope::Shared.dir(home).join("pkg-a").exists());
        assert!(!Scope::CliOnly.dir(home).join("pkg-b").exists());
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(!crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_bnew1_disable_resume_rejects_corrupt_backup_and_preserves_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        // 模拟中断：A 已撤销，B 仍在原目标，批次 disabling、工具仍启用
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        let rec_b = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-b")
            .unwrap();
        let state = classify_enable_record(home, &conn, rec_b).unwrap();
        apply_enable_state(home, &conn, rec_b, state).unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        // B 的唯一恢复备份丢失，同时仓库升级到新版本
        std::fs::remove_dir_all(rec_b.backup_path.as_ref().unwrap()).unwrap();
        std::fs::write(repo_b.join("references/probe.txt"), "B2").unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(
            errs.iter().any(|e| e.contains("disable snapshot backup")),
            "{errs:?}"
        );
        let target_b = Scope::CliOnly.dir(home).join("pkg-b");
        assert_eq!(
            std::fs::read_to_string(target_b.join("references/probe.txt")).unwrap(),
            "B1",
            "备份失效时必须保留未撤销目标"
        );
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-b")
            .unwrap()
            .is_some());
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
        assert!(crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_m1_disable_phase_persist_failure_stops_file_rollback() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        // 恢复两者到启用前状态以模拟一次新的禁用执行
        for r in &snapshot {
            let st = classify_enable_record(home, &conn, r).unwrap();
            apply_enable_state(home, &conn, r, st).unwrap();
        }
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        // B 外部修改导致撤销失败；同时阶段落库被触发器拒绝
        std::fs::write(
            Scope::CliOnly.dir(home).join("pkg-b/references/probe.txt"),
            "USER",
        )
        .unwrap();
        conn.execute(
            "CREATE TRIGGER fail_toggle_phase BEFORE UPDATE ON antigravity_toggle_jobs
             WHEN NEW.phase = 'rollback'
             BEGIN SELECT RAISE(FAIL, 'injected phase failure'); END;",
            [],
        )
        .unwrap();
        let errs = disable_from_snapshot(home, &conn, &snapshot);
        assert!(
            errs.iter()
                .any(|e| e.contains("rollback phase persist failed")),
            "{errs:?}"
        );
        assert!(!Scope::Shared.dir(home).join("pkg-a").exists());
        assert!(Scope::CliOnly.dir(home).join("pkg-b").exists());
        assert!(
            dao::get_toggle_job_conn(&conn)
                .unwrap()
                .is_some_and(|j| j.phase == "disabling"),
            "阶段落库失败后不得回退文件"
        );
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
    }

    #[test]
    fn agy_actions_m3_toggle_and_preset_batches_mutually_exclude() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        // 仅 MCP 的未完成预设步骤也必须阻止工具禁用
        dao::add_preset_progress_conn(
            &conn,
            "preset-mcp-only",
            "antigravity",
            1,
            "mcp_enable",
            "mcp-x",
            "prepared",
            "{}",
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(
            errs.iter()
                .any(|e| e.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING")),
            "{errs:?}"
        );
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
        // 清除预设步骤后挂起启停批次，普通 Skill 动作与同步必须拒绝
        conn.execute("DELETE FROM antigravity_preset_progress", [])
            .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let err = execute_action_engine(
            home,
            &conn,
            &Action::Assign {
                id: "skill-pkg-a".into(),
                revision: "v".into(),
                scope: Scope::CliOnly,
            },
            false,
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_TOOL_TOGGLE_PENDING"), "{err}");
        let report = sync_assigned_after_repo_update_engine(home, &conn, false);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.code == "ANTIGRAVITY_TOOL_TOGGLE_PENDING"),
            "{:?}",
            report.issues
        );
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
    }

    #[test]
    fn agy_actions_b4_1_enable_rollback_rejects_corrupt_backup_before_undeploy() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        // 模拟启用回滚中断：A 已恢复，批次处于 rollback
        let rec_a = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap();
        let state = classify_enable_record(home, &conn, rec_a).unwrap();
        apply_enable_state(home, &conn, rec_a, state).unwrap();
        dao::save_toggle_job_conn(&conn, true, "rollback").unwrap();
        // 恢复中断期间 A1 的禁用备份损坏，仓库升级 A2
        let rec_b = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-b")
            .unwrap();
        std::fs::remove_dir_all(rec_b.backup_path.as_ref().unwrap()).unwrap();
        std::fs::write(repo_b.join("references/probe.txt"), "B2").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(
            errs.iter().any(|e| e.contains("disable snapshot backup")),
            "{errs:?}"
        );
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "A1",
            "来源校验失败不得撤销已恢复的 A1"
        );
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(!crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_b5_1_missing_target_disable_backs_up_repo_survives_overwrite() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        std::fs::remove_dir_all(Scope::Shared.dir(home).join("pkg-a")).unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snap = dao::list_disabled_deployments_conn(&conn).unwrap();
        assert!(
            snap[0].backup_path.is_some(),
            "目标缺失时必须从仓库建立独立备份"
        );
        // 正常覆盖安装仓库为 A2
        std::fs::write(repo_a.join("references/probe.txt"), "A2").unwrap();
        let errs = rebuild_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "A1",
            "启用应使用独立备份恢复旧版本而非被覆盖的仓库"
        );
        // 覆盖守卫必须验证独立备份真实可用，而不是只看路径存在
        let digest = package::digest_package(&repo_a).unwrap();
        let backup = deploy::work_root(home).join("tool-disabled/test/skill-old");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        package::copy_package(&repo_a, &backup).unwrap();
        let rec = dao::DisabledDeploymentRecord {
            extension_id: "skill-old".into(),
            scope: "shared".into(),
            target_key: "/tmp/old".into(),
            source_digest: digest.clone(),
            deployed_digest: digest.clone(),
            revision: 1,
            assignment_enabled: true,
            assignment_link_status: "managed".into(),
            backup_path: Some(backup.to_string_lossy().to_string()),
            target_missing_before: false,
        };
        dao::replace_disabled_deployments_tx(&conn, &[rec.clone()]).unwrap();
        ensure_repo_overwrite_allowed(home, &conn, "skill-old").unwrap();
        std::fs::remove_dir_all(&backup).unwrap();
        let err = ensure_repo_overwrite_allowed(home, &conn, "skill-old").unwrap_err();
        assert!(err.contains("backup unavailable or corrupt"), "{err}");
        package::copy_package(&repo_a, &backup).unwrap();
        std::fs::write(backup.join("references/probe.txt"), "corrupt").unwrap();
        let err = ensure_repo_overwrite_allowed(home, &conn, "skill-old").unwrap_err();
        assert!(err.contains("backup unavailable or corrupt"), "{err}");
        // 预设基底无有效独立备份同样拒绝覆盖
        dao::delete_disabled_deployments_conn(&conn).unwrap();
        let base_backup = deploy::work_root(home).join("preset-base/test/skill-b");
        let base_rec = dao::BaseDeploymentRecord {
            extension_id: "skill-pkg-b".into(),
            scope: "shared".into(),
            target_key: "/tmp/base".into(),
            source_digest: digest.clone(),
            deployed_digest: digest.clone(),
            revision: 1,
            backup_path: Some(base_backup.to_string_lossy().to_string()),
        };
        dao::replace_base_deployments_tx(&conn, &[base_rec]).unwrap();
        let err = ensure_repo_overwrite_allowed(home, &conn, "skill-pkg-b").unwrap_err();
        assert!(
            err.contains("base snapshot backup unavailable or corrupt"),
            "{err}"
        );
        std::fs::create_dir_all(base_backup.parent().unwrap()).unwrap();
        package::copy_package(&repo_a, &base_backup).unwrap();
        ensure_repo_overwrite_allowed(home, &conn, "skill-pkg-b").unwrap();
        std::fs::write(base_backup.join("references/probe.txt"), "corrupt").unwrap();
        let err = ensure_repo_overwrite_allowed(home, &conn, "skill-pkg-b").unwrap_err();
        assert!(
            err.contains("base snapshot backup unavailable or corrupt"),
            "{err}"
        );
    }

    #[test]
    fn agy_actions_m6_1_enable_final_backup_corrupt_preserves_snapshot() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let backup = snapshot[0].backup_path.clone().unwrap();
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_dir_all(&backup).unwrap();
            }));
        });
        let errs = rebuild_all_deployments_engine(home, &conn, false);
        assert!(
            errs.iter()
                .any(|e| e.contains("backup unavailable or corrupt")),
            "{errs:?}"
        );
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 1);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
        assert!(!crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_m6_1_disable_rollback_final_external_change_preserves_snapshot() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "rollback").unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::write(target.join("references/probe.txt"), "EXTERNAL").unwrap();
            }));
        });
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(
            errs.iter().any(|e| e.contains("restored state mismatch")),
            "{errs:?}"
        );
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 1);
        assert!(dao::get_toggle_job_conn(&conn)
            .unwrap()
            .is_some_and(|j| j.phase == "rollback"));
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "EXTERNAL"
        );
    }

    #[test]
    fn agy_actions_b5_2_enable_final_verify_preserves_snapshot_on_external_edit() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let hook_target = Scope::Shared.dir(home).join("pkg-a");
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::write(hook_target.join("references/probe.txt"), "EXTERNAL").unwrap();
            }));
        });
        let errs = rebuild_all_deployments_engine(home, &conn, false);
        assert!(
            errs.iter().any(|e| e.contains("restored state mismatch")),
            "{errs:?}"
        );
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(snapshot
            .iter()
            .all(|r| Path::new(r.backup_path.as_ref().unwrap()).is_dir()));
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
        assert!(!crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "EXTERNAL"
        );
    }

    #[test]
    fn agy_actions_b7_1_overwrite_guard_case_insensitive_and_none_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "Pkg-A", "A1");
        let repo = home.join(".tuvis/skills/Pkg-A");
        let digest = package::digest_package(&repo).unwrap();
        let backup = deploy::work_root(home).join("tool-disabled/test-case/safe");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        package::copy_package(&repo, &backup).unwrap();
        let rec = dao::DisabledDeploymentRecord {
            extension_id: "skill-Pkg-A".into(),
            scope: "shared".into(),
            target_key: "/tmp/a".into(),
            source_digest: digest.clone(),
            deployed_digest: digest.clone(),
            revision: 1,
            assignment_enabled: true,
            assignment_link_status: "managed".into(),
            backup_path: Some(backup.to_string_lossy().to_string()),
            target_missing_before: false,
        };
        dao::replace_disabled_deployments_tx(&conn, &[rec]).unwrap();
        ensure_repo_overwrite_allowed(home, &conn, "skill-pkg-a").unwrap();
        std::fs::remove_dir_all(&backup).unwrap();
        let err = ensure_repo_overwrite_allowed(home, &conn, "skill-pkg-a").unwrap_err();
        assert!(err.contains("backup unavailable or corrupt"), "{err}");
        // 明确 backup_path=None 的禁用快照/基底必须拒绝覆盖
        let none_rec = dao::DisabledDeploymentRecord {
            extension_id: "skill-Pkg-A".into(),
            backup_path: None,
            ..dao::list_disabled_deployments_conn(&conn)
                .unwrap()
                .remove(0)
        };
        dao::replace_disabled_deployments_tx(&conn, &[none_rec]).unwrap();
        let err = ensure_repo_overwrite_allowed(home, &conn, "skill-pkg-a").unwrap_err();
        assert!(
            err.contains("disabled snapshot backup unavailable or corrupt"),
            "{err}"
        );
        dao::delete_disabled_deployments_conn(&conn).unwrap();
        let none_base = dao::BaseDeploymentRecord {
            extension_id: "skill-Pkg-A".into(),
            scope: "shared".into(),
            target_key: "/tmp/b".into(),
            source_digest: digest.clone(),
            deployed_digest: digest,
            revision: 1,
            backup_path: None,
        };
        dao::replace_base_deployments_tx(&conn, &[none_base]).unwrap();
        let err = ensure_repo_overwrite_allowed(home, &conn, "skill-pkg-a").unwrap_err();
        assert!(
            err.contains("base snapshot backup unavailable or corrupt"),
            "{err}"
        );
    }

    #[test]
    fn agy_actions_b7_2_mid_batch_backup_loss_repaired_from_safety_copy() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        // 恢复目标以模拟一次新的禁用批次
        for r in &snapshot {
            let st = classify_enable_record(home, &conn, r).unwrap();
            apply_enable_state(home, &conn, r, st).unwrap();
        }
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let target_b_backup = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-b")
            .unwrap()
            .backup_path
            .clone()
            .unwrap();
        TOGGLE_BEFORE_UNDEPLOY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |ext: &str| {
                if ext == "skill-pkg-b" {
                    let _ = std::fs::remove_dir_all(&target_b_backup);
                }
            }));
        });
        let errs = disable_from_snapshot(home, &conn, &snapshot);
        TOGGLE_BEFORE_UNDEPLOY_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!Scope::Shared.dir(home).join("pkg-a").exists());
        assert!(!Scope::CliOnly.dir(home).join("pkg-b").exists());
        let after = dao::list_disabled_deployments_conn(&conn).unwrap();
        assert_eq!(after.len(), 2);
        let repaired = after
            .iter()
            .find(|r| r.extension_id == "skill-pkg-b")
            .unwrap()
            .backup_path
            .as_deref()
            .unwrap();
        assert!(
            package::digest_package(Path::new(repaired)).ok().as_deref()
                == Some(
                    after
                        .iter()
                        .find(|r| r.extension_id == "skill-pkg-b")
                        .unwrap()
                        .deployed_digest
                        .as_str()
                ),
            "批次中损坏的快照备份应从安全副本修复"
        );
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(!crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_m7_1_strict_tool_enabled_query_errors() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::agent_tool::ensure_tool_rows_conn(&conn).unwrap();
        assert!(
            crate::database::dao::agent_tool::get_tool_enabled_checked_conn(&conn, "antigravity")
                .unwrap()
        );
        conn.execute("DELETE FROM agent_tools WHERE id = 'antigravity'", [])
            .unwrap();
        assert!(
            crate::database::dao::agent_tool::get_tool_enabled_checked_conn(&conn, "antigravity")
                .unwrap()
        );
        conn.execute("DROP TABLE agent_tools", []).unwrap();
        let err =
            crate::database::dao::agent_tool::get_tool_enabled_checked_conn(&conn, "antigravity")
                .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_TOOL_STATE_READ_FAIL"), "{err}");
    }

    #[test]
    fn agy_actions_b8_2_persisted_safety_dir_repairs_backup_across_restart() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        for r in &snapshot {
            let st = classify_enable_record(home, &conn, r).unwrap();
            apply_enable_state(home, &conn, r, st).unwrap();
        }
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let safety =
            open_or_create_toggle_safety_backups(home, &conn, &snapshot, "disable").unwrap();
        let safety_root = safety.root.clone();
        let job = dao::get_toggle_job_conn(&conn).unwrap().unwrap();
        assert_eq!(
            job.safety_dir.as_deref().map(PathBuf::from),
            Some(safety_root.clone()),
            "安全副本目录必须在破坏性操作前持久化到启停任务"
        );
        let backup = snapshot[0].backup_path.clone().unwrap();
        std::fs::remove_dir_all(&backup).unwrap();
        // 模拟重启后继续禁用批次：应从持久化安全副本修复缺失的快照备份再撤销
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!Scope::Shared.dir(home).join("pkg-a").exists());
        let after = dao::list_disabled_deployments_conn(&conn).unwrap();
        assert_eq!(after.len(), 1);
        let repaired = after[0].backup_path.as_ref().unwrap();
        assert_eq!(
            package::digest_package(Path::new(repaired)).unwrap(),
            after[0].deployed_digest
        );
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(!safety_root.exists());
        assert!(!crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_b9_1_disable_rollback_reuses_persisted_safety_after_restart() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        for r in &snapshot {
            let st = classify_enable_record(home, &conn, r).unwrap();
            apply_enable_state(home, &conn, r, st).unwrap();
        }
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let safety =
            open_or_create_toggle_safety_backups(home, &conn, &snapshot, "disable").unwrap();
        let safety_root = safety.root.clone();
        // 模拟 A 已撤销且普通快照备份丢失，B 仍在；批次进入 rollback 后重启
        let rec_a = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap();
        deploy::undeploy_skill(home, &conn, "skill-pkg-a").unwrap();
        std::fs::remove_dir_all(rec_a.backup_path.as_ref().unwrap()).unwrap();
        set_toggle_job_phase(&conn, false, "rollback").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
        assert!(Scope::CliOnly.dir(home).join("pkg-b").is_dir());
        assert!(dao::list_disabled_deployments_conn(&conn)
            .unwrap()
            .is_empty());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
        assert!(!safety_root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn agy_actions_b9_2_unreadable_safety_backup_preserved_not_deleted() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let st = classify_enable_record(home, &conn, &snapshot[0]).unwrap();
        apply_enable_state(home, &conn, &snapshot[0], st).unwrap();
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let safety =
            open_or_create_toggle_safety_backups(home, &conn, &snapshot, "disable").unwrap();
        let safety_entry = safety.entries[0].1.clone();
        let secret_file = safety_entry.join("references/probe.txt");
        std::fs::set_permissions(&secret_file, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::remove_dir_all(snapshot[0].backup_path.as_ref().unwrap()).unwrap();
        set_toggle_job_phase(&conn, false, "rollback").unwrap();
        let errs = finish_disable_rollback_engine(home, &conn);
        assert!(
            errs.iter().any(|e| e.contains("safety backup unreadable")),
            "{errs:?}"
        );
        assert!(safety_entry.is_dir(), "摘要读取失败不得删除安全副本目录");
        std::fs::set_permissions(&secret_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(std::fs::read_to_string(&secret_file).unwrap(), "A1");
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_m9_1_disable_rollback_restores_missing_target_ledger_without_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let before_a = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        std::fs::remove_dir_all(Scope::Shared.dir(home).join("pkg-a")).unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let rec_a = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap();
        assert!(rec_a.target_missing_before, "禁用快照必须记录目标原本缺失");
        assert!(rec_a.backup_path.is_some());
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "rollback").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let restored_a = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        assert_eq!(restored_a.scope, before_a.scope);
        assert_eq!(restored_a.target_key, before_a.target_key);
        assert_eq!(restored_a.deployed_digest, before_a.deployed_digest);
        assert_eq!(restored_a.revision, before_a.revision);
        assert!(
            !Scope::Shared.dir(home).join("pkg-a").exists(),
            "禁用失败回滚必须保持原本缺失的目标，不得重新部署"
        );
        let (enabled, status): (i64, String) = conn
            .query_row(
                "SELECT enabled, link_status FROM extension_assignments
                 WHERE extension_id = 'skill-pkg-a' AND agent_tool_id = 'antigravity'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(enabled, 1);
        assert_eq!(status, "managed");
        assert!(Scope::CliOnly.dir(home).join("pkg-b").is_dir());
        assert!(crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    #[test]
    fn agy_actions_b10_1_non_directory_backup_path_preserved_on_repair() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let st = classify_enable_record(home, &conn, &snapshot[0]).unwrap();
        apply_enable_state(home, &conn, &snapshot[0], st).unwrap();
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let _safety =
            open_or_create_toggle_safety_backups(home, &conn, &snapshot, "disable").unwrap();
        let backup_path = PathBuf::from(snapshot[0].backup_path.as_ref().unwrap());
        std::fs::remove_dir_all(&backup_path).unwrap();
        std::fs::write(&backup_path, b"user-file-not-managed").unwrap();
        set_toggle_job_phase(&conn, false, "rollback").unwrap();
        let errs = finish_disable_rollback_engine(home, &conn);
        assert!(
            errs.iter().any(|e| e.contains("occupied by non-directory")),
            "{errs:?}"
        );
        assert_eq!(
            std::fs::read(&backup_path).unwrap(),
            b"user-file-not-managed",
            "非目录占用必须保留，不得删除后写入备份"
        );
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_b12_1_persisted_repair_conflict_blocks_auto_overwrite() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-ext", "EXT");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let st = classify_enable_record(home, &conn, &snapshot[0]).unwrap();
        apply_enable_state(home, &conn, &snapshot[0], st).unwrap();
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let safety =
            open_or_create_toggle_safety_backups(home, &conn, &snapshot, "disable").unwrap();
        assert!(safety.root.is_dir());
        // 模拟上次修复已检测到外部变化并持久化冲突标志，同时备份路径是外部新内容
        let backup = PathBuf::from(snapshot[0].backup_path.as_ref().unwrap());
        std::fs::remove_dir_all(&backup).unwrap();
        let external = home.join(".tuvis/skills/pkg-ext");
        package::copy_package(&external, &backup).unwrap();
        dao::set_toggle_job_safety_conflict_conn(&conn, true, Some("skill-pkg-a")).unwrap();
        set_toggle_job_phase(&conn, false, "rollback").unwrap();
        let errs = finish_disable_rollback_engine(home, &conn);
        assert!(
            errs.iter()
                .any(|e| e.contains("ANTIGRAVITY_REPAIR_CONFLICT")),
            "{errs:?}"
        );
        assert!(backup.is_dir());
        assert_eq!(
            package::digest_package(&backup).unwrap(),
            package::digest_package(&external).unwrap(),
            "冲突标志下不得覆盖外部变化后的备份路径"
        );
        assert!(dao::get_toggle_job_conn(&conn)
            .unwrap()
            .is_some_and(|j| j.safety_conflict));
    }

    #[test]
    fn agy_actions_b14_1_initial_safety_interrupt_does_not_block_remaining_entries() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &source_digest_of_repo(home, "pkg-b").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let root = deploy::work_root(home).join("tool-disabled/b14-init");
        std::fs::create_dir_all(&root).unwrap();
        let rec_a = snapshot
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap();
        let safe_a = root.join(super::super::fs_token("safe", "skill-pkg-a"));
        package::copy_package(Path::new(rec_a.backup_path.as_ref().unwrap()), &safe_a).unwrap();
        dao::set_toggle_job_safety_conn(&conn, Some(&root.to_string_lossy())).unwrap();
        // 模拟创建 A 安全副本后、清除初始化标志前中断；B 安全副本尚未创建
        dao::set_toggle_job_safety_conflict_conn(&conn, true, Some("skill-pkg-a")).unwrap();
        let safety =
            open_or_create_toggle_safety_backups(home, &conn, &snapshot, "disable").unwrap();
        assert_eq!(safety.entries.len(), 2);
        let job = dao::get_toggle_job_conn(&conn).unwrap().unwrap();
        assert!(!job.safety_conflict);
        assert!(job.safety_conflict_ext.is_none());
    }

    #[test]
    fn agy_actions_b15_1_resume_interrupted_corrupt_backup_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let st = classify_enable_record(home, &conn, &snapshot[0]).unwrap();
        apply_enable_state(home, &conn, &snapshot[0], st).unwrap();
        conn.execute(
            "UPDATE agent_tools SET enabled = 1 WHERE id = 'antigravity'",
            [],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        let safety =
            open_or_create_toggle_safety_backups(home, &conn, &snapshot, "disable").unwrap();
        let safe_entry = safety.entries[0].1.clone();
        let backup = PathBuf::from(snapshot[0].backup_path.as_ref().unwrap());
        let parent = backup.parent().unwrap().to_path_buf();
        // 构造“损坏备份已移入隔离目录、有效暂存副本已就绪、尚未安装”的中断现场
        let quarantine = parent.join(run_token("quarantine-resume"));
        package::copy_package(&safe_entry, &quarantine).unwrap();
        std::fs::write(quarantine.join("references/probe.txt"), "CORRUPT").unwrap();
        let corrupt_digest = package::digest_package(&quarantine).unwrap();
        assert_ne!(corrupt_digest, snapshot[0].deployed_digest);
        std::fs::remove_dir_all(&backup).unwrap();
        let tmp = parent.join(run_token("repair-resume"));
        package::copy_package(&safe_entry, &tmp).unwrap();
        let meta = ToggleRepairMeta {
            kind: "snapshot".into(),
            extension_id: "skill-pkg-a".into(),
            dest: backup.to_string_lossy().to_string(),
            temp_path: tmp.to_string_lossy().to_string(),
            quarantine_path: quarantine.to_string_lossy().to_string(),
            expected_digest: snapshot[0].deployed_digest.clone(),
            corrupt_digest,
        };
        set_repair_meta(&conn, Some(&meta)).unwrap();
        dao::set_toggle_job_safety_conflict_conn(&conn, true, Some("skill-pkg-a")).unwrap();
        let errs = finish_disable_rollback_engine(home, &conn);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!quarantine.exists() && !tmp.exists());
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("pkg-a/references/probe.txt"))
                .unwrap(),
            "A1"
        );
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
    }

    #[test]
    fn agy_actions_b18_1_enable_rollback_final_removed_state_check() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &source_digest_of_repo(home, "pkg-a").unwrap(),
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let snapshot = dao::list_disabled_deployments_conn(&conn).unwrap();
        let st = classify_enable_record(home, &conn, &snapshot[0]).unwrap();
        apply_enable_state(home, &conn, &snapshot[0], st).unwrap();
        dao::save_toggle_job_conn(&conn, true, "rollback").unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        let hook_target = target.clone();
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::create_dir_all(&hook_target).unwrap();
                std::fs::write(hook_target.join("EXTERNAL"), b"x").unwrap();
            }));
        });
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(
            errs.iter()
                .any(|e| e.contains("ANTIGRAVITY_DEPLOY_CONFLICT")),
            "{errs:?}"
        );
        assert!(target.join("EXTERNAL").exists());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 1);
    }

    #[test]
    fn agy_actions_m26_1_revision_token_not_reused_after_undeploy_reassign() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";
        let repo = home.join(".tuvis/skills/pkg-a");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(home, &conn, id, "pkg-a", Scope::CliOnly, &repo, &digest).unwrap();
        let old_token = current_revision(&conn, id, &digest).unwrap();
        execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: id.into(),
                revision: old_token.clone(),
            },
            false,
        )
        .unwrap();
        // 撤销后重新分配到其它作用域：新部署令牌必须与旧代际不同
        deploy_assign(home, &conn, id, "pkg-a", Scope::Shared, &repo, &digest).unwrap();
        let new_token = current_revision(&conn, id, &digest).unwrap();
        assert_ne!(old_token, new_token, "撤销重建不得复用旧 revision 令牌");
        let err = execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: id.into(),
                revision: old_token,
            },
            false,
        )
        .unwrap_err();
        assert!(err.contains("REVISION_STALE"), "{err}");
        assert!(dao::get_deployment_conn(&conn, id).unwrap().is_some());
        assert!(Scope::Shared.dir(home).join("pkg-a").is_dir());
    }

    #[test]
    fn agy_actions_m27_1_engine_rejects_source_changed_after_confirmed_revision() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let id = "skill-pkg-a";
        let repo = home.join(".tuvis/skills/pkg-a");
        let old_digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(home, &conn, id, "pkg-a", Scope::CliOnly, &repo, &old_digest).unwrap();
        let target = Scope::CliOnly.dir(home).join("pkg-a");
        let before = package::digest_package(&target).unwrap();
        std::fs::write(repo.join("references/probe.txt"), "A2").unwrap();
        let err = deploy_assign(home, &conn, id, "pkg-a", Scope::CliOnly, &repo, &old_digest)
            .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_REVISION_STALE"), "{err}");
        assert_eq!(package::digest_package(&target).unwrap(), before);
        let rec = dao::get_deployment_conn(&conn, id).unwrap().unwrap();
        assert_eq!(rec.source_digest, old_digest);
    }

    #[test]
    fn agy_actions_m27_2_import_registration_error_propagates_and_retries() {
        let t = tempfile::tempdir().unwrap();
        let home_root = t.path();
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let repo_dest = home_root.join(".tuvis/skills/pkg-a");
        std::fs::create_dir_all(&repo_dest).unwrap();
        conn.execute(
            "CREATE TRIGGER fail_extensions_insert BEFORE INSERT ON extensions
             BEGIN SELECT RAISE(FAIL, 'simulated disk full'); END;",
            [],
        )
        .unwrap();
        let err = register_repo_extension(&conn, "skill-pkg-a", "pkg-a", &repo_dest).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_REPO_REGISTER_FAIL"), "{err}");
        conn.execute("DROP TRIGGER fail_extensions_insert", [])
            .unwrap();
        register_repo_extension(&conn, "skill-pkg-a", "pkg-a", &repo_dest).unwrap();
        let (kind, name): (String, String) = conn
            .query_row(
                "SELECT kind, name FROM extensions WHERE id = 'skill-pkg-a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((kind.as_str(), name.as_str()), ("skill", "pkg-a"));
    }

    #[test]
    fn agy_actions_b32_2_disable_rejects_target_reappeared_after_missing_prestate() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo = home.join(".tuvis/skills/pkg-a");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo,
            &digest,
        )
        .unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        std::fs::remove_dir_all(&target).unwrap();
        let hook_target = target.clone();
        let hook_repo = repo.clone();
        TOGGLE_BEFORE_UNDEPLOY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |_| {
                package::copy_package(&hook_repo, &hook_target).unwrap();
            }));
        });
        let errs = disable_all_deployments_engine(home, &conn, false);
        TOGGLE_BEFORE_UNDEPLOY_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(errs.iter().any(|e| e.contains("reappeared")), "{errs:?}");
        assert!(target.is_dir(), "外部同摘要目标必须保留");
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .is_some());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
        // 清除外部占位后重试恢复可收尾
        std::fs::remove_dir_all(&target).unwrap();
        let retry = recover_toggle_job_engine(home, &conn, false);
        assert!(retry.is_empty(), "{retry:?}");
        assert!(!target.exists());
    }

    #[test]
    fn agy_actions_b32_2_toggle_recovery_preserves_reappeared_missing_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo = home.join(".tuvis/skills/pkg-a");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo,
            &digest,
        )
        .unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        let target = PathBuf::from(&rec.target_key);
        let backup = deploy::work_root(home)
            .join("tool-disabled")
            .join("manual-backup");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        package::copy_package(&repo, &backup).unwrap();
        std::fs::remove_dir_all(&target).unwrap();
        dao::replace_disabled_deployments_tx(
            &conn,
            &[dao::DisabledDeploymentRecord {
                extension_id: rec.extension_id.clone(),
                scope: rec.scope.clone(),
                target_key: rec.target_key.clone(),
                source_digest: rec.source_digest.clone(),
                deployed_digest: rec.deployed_digest.clone(),
                revision: rec.revision,
                assignment_enabled: true,
                assignment_link_status: "managed".into(),
                backup_path: Some(backup.to_string_lossy().to_string()),
                target_missing_before: true,
            }],
        )
        .unwrap();
        dao::save_toggle_job_conn(&conn, false, "disabling").unwrap();
        package::copy_package(&repo, &target).unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(errs.iter().any(|e| e.contains("reappeared")), "{errs:?}");
        assert!(target.is_dir(), "重启恢复不得撤销外部同摘要目标");
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .is_some());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_m1_rescan_check_only_and_filtered_sync() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let digest_a = source_digest_of_repo(home, "pkg-a").unwrap();
        let digest_b = source_digest_of_repo(home, "pkg-b").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &digest_a,
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::CliOnly,
            &repo_b,
            &digest_b,
        )
        .unwrap();
        let target_a = Scope::Shared.dir(home).join("pkg-a");
        let target_b = Scope::CliOnly.dir(home).join("pkg-b");
        std::fs::write(repo_a.join("references/probe.txt"), "A2").unwrap();
        let a_before = package::digest_package(&target_a).unwrap();
        // 纯扫描仅报告差异，不写任何受管副本
        let report =
            sync_assigned_after_repo_update_engine_filtered(home, &conn, false, None, true);
        assert!(report.synced.is_empty());
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.extension_id == "skill-pkg-a" && i.state == "pending_sync"),
            "{report:?}"
        );
        assert_eq!(package::digest_package(&target_a).unwrap(), a_before);
        assert_eq!(
            std::fs::read_to_string(target_a.join("references/probe.txt")).unwrap(),
            "A1"
        );
        // 仅更新 B 的事件不连坐同步先前待同步 A
        let ids_b: std::collections::BTreeSet<String> =
            std::iter::once("skill-pkg-b".to_string()).collect();
        let report_b = sync_assigned_after_repo_update_engine_filtered(
            home,
            &conn,
            false,
            Some(&ids_b),
            false,
        );
        assert!(report_b.synced.is_empty(), "{report_b:?}");
        assert_eq!(
            std::fs::read_to_string(target_a.join("references/probe.txt")).unwrap(),
            "A1"
        );
        // 显式同步 A 才更新目标
        let ids_a: std::collections::BTreeSet<String> =
            std::iter::once("skill-pkg-a".to_string()).collect();
        let report_a = sync_assigned_after_repo_update_engine_filtered(
            home,
            &conn,
            false,
            Some(&ids_a),
            false,
        );
        assert_eq!(report_a.synced, vec!["skill-pkg-a".to_string()]);
        assert_eq!(
            std::fs::read_to_string(target_a.join("references/probe.txt")).unwrap(),
            "A2"
        );
        assert!(target_b.is_dir());
    }

    #[test]
    fn agy_actions_m2_sync_report_classifies_both_changed_as_conflict() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo = home.join(".tuvis/skills/pkg-a");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo,
            &digest,
        )
        .unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        std::fs::write(repo.join("references/probe.txt"), "A2").unwrap();
        std::fs::write(target.join("references/probe.txt"), "EXTERNAL").unwrap();
        let report = sync_assigned_after_repo_update_engine(home, &conn, false);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.extension_id == "skill-pkg-a" && i.state == "conflict"),
            "{report:?}"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("references/probe.txt")).unwrap(),
            "EXTERNAL"
        );
    }

    #[test]
    fn agy_actions_b2_enable_rollback_undoes_batch_created_target_after_missing_snapshot() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let digest_a = source_digest_of_repo(home, "pkg-a").unwrap();
        let digest_b = source_digest_of_repo(home, "pkg-b").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &digest_a,
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::Shared,
            &repo_b,
            &digest_b,
        )
        .unwrap();
        let target_a = Scope::Shared.dir(home).join("pkg-a");
        let target_b = Scope::Shared.dir(home).join("pkg-b");
        std::fs::remove_dir_all(&target_a).unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let records = dao::list_disabled_deployments_conn(&conn).unwrap();
        let rec_a = records
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap()
            .clone();
        assert!(rec_a.target_missing_before);
        // 模拟启用批次：A 已由本批次恢复并记录身份，随后批次失败进入回滚
        let state_a = classify_enable_record(home, &conn, &rec_a).unwrap();
        apply_enable_state(home, &conn, &rec_a, state_a).unwrap();
        assert!(target_a.is_dir());
        assert!(target_b.is_dir() || !target_b.exists());
        dao::save_toggle_job_conn(&conn, true, "rollback").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!target_a.exists(), "本批次创建的 A 目标必须被撤回");
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .is_none());
        assert!(!crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        // 再次启用可正常收尾
        let errs = rebuild_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(target_a.is_dir() && target_b.is_dir());
        assert!(crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
        assert!(dao::list_disabled_deployments_conn(&conn)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn agy_actions_b2_enable_rollback_preserves_external_same_digest_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let digest_a = source_digest_of_repo(home, "pkg-a").unwrap();
        let digest_b = source_digest_of_repo(home, "pkg-b").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &digest_a,
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::Shared,
            &repo_b,
            &digest_b,
        )
        .unwrap();
        let target_a = Scope::Shared.dir(home).join("pkg-a");
        std::fs::remove_dir_all(&target_a).unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let records = dao::list_disabled_deployments_conn(&conn).unwrap();
        let rec_a = records
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap()
            .clone();
        let state_a = classify_enable_record(home, &conn, &rec_a).unwrap();
        apply_enable_state(home, &conn, &rec_a, state_a).unwrap();
        // 外部替换为同摘要但不同身份目录（保留旧目录以确保新目录不复用 inode）
        let keep_a = Scope::Shared.dir(home).join("pkg-a-old-keep");
        std::fs::rename(&target_a, &keep_a).unwrap();
        package::copy_package(&repo_a, &target_a).unwrap();
        assert_ne!(
            deploy::target_fs_identity(&keep_a),
            deploy::target_fs_identity(&target_a)
        );
        dao::save_toggle_job_conn(&conn, true, "rollback").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(
            errs.iter()
                .any(|e| e.contains("identity changed externally")),
            "{errs:?}"
        );
        assert!(target_a.is_dir(), "外部同摘要替换目录必须保留");
        assert!(dao::list_disabled_deployments_conn(&conn).unwrap().len() == 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_b2_r1_resume_after_deploy_commit_does_not_claim_external_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let digest_a = source_digest_of_repo(home, "pkg-a").unwrap();
        let digest_b = source_digest_of_repo(home, "pkg-b").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &digest_a,
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::Shared,
            &repo_b,
            &digest_b,
        )
        .unwrap();
        let target_a = Scope::Shared.dir(home).join("pkg-a");
        std::fs::remove_dir_all(&target_a).unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let records = dao::list_disabled_deployments_conn(&conn).unwrap();
        let rec_a = records
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap()
            .clone();
        let state_a = classify_enable_record(home, &conn, &rec_a).unwrap();
        apply_enable_state(home, &conn, &rec_a, state_a).unwrap();
        // 模拟“部署已提交但启用动作尚未更新为 applied”的中断窗口
        let act = dao::get_enable_action_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        dao::upsert_enable_action_conn(
            &conn,
            &dao::EnableActionRecord {
                target_identity: String::new(),
                phase: "prepared".into(),
                ..act
            },
        )
        .unwrap();
        // 外部替换为同摘要异身份目录（保留旧目录以确保新目录不复用 inode）
        let keep_a = Scope::Shared.dir(home).join("pkg-a-old-keep");
        std::fs::rename(&target_a, &keep_a).unwrap();
        package::copy_package(&repo_a, &target_a).unwrap();
        assert_ne!(
            deploy::target_fs_identity(&keep_a),
            deploy::target_fs_identity(&target_a)
        );
        // 底层持久化的部署身份仍属于原批次，续办不得用当前目录摘要重新认领
        assert!(dao::get_deployment_identity_conn(&conn, "skill-pkg-a")
            .unwrap()
            .is_some());
        dao::save_toggle_job_conn(&conn, true, "enabling").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(!errs.is_empty(), "外部同摘要替换必须被拒绝");
        assert!(
            errs.iter().any(|e| e.contains("identity mismatch")
                || e.contains("ownership proof")
                || e.contains("externally")),
            "{errs:?}"
        );
        assert!(target_a.is_dir(), "外部替换目录必须保留");
        let act_after = dao::get_enable_action_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        assert_eq!(act_after.phase, "prepared", "不得用当前外部目录补认身份");
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_b1_applied_enable_resume_detects_external_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let digest_a = source_digest_of_repo(home, "pkg-a").unwrap();
        let digest_b = source_digest_of_repo(home, "pkg-b").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &digest_a,
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::Shared,
            &repo_b,
            &digest_b,
        )
        .unwrap();
        let target_a = Scope::Shared.dir(home).join("pkg-a");
        std::fs::remove_dir_all(&target_a).unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let records = dao::list_disabled_deployments_conn(&conn).unwrap();
        let rec_a = records
            .iter()
            .find(|r| r.extension_id == "skill-pkg-a")
            .unwrap()
            .clone();
        let state_a = classify_enable_record(home, &conn, &rec_a).unwrap();
        apply_enable_state(home, &conn, &rec_a, state_a).unwrap();
        let act = dao::get_enable_action_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        assert_eq!(act.phase, "applied");
        let keep_a = Scope::Shared.dir(home).join("pkg-a-old-keep");
        std::fs::rename(&target_a, &keep_a).unwrap();
        package::copy_package(&repo_a, &target_a).unwrap();
        assert_ne!(
            deploy::target_fs_identity(&keep_a),
            deploy::target_fs_identity(&target_a)
        );
        dao::save_toggle_job_conn(&conn, true, "enabling").unwrap();
        let errs = recover_toggle_job_engine(home, &conn, false);
        assert!(
            errs.iter()
                .any(|e| e.contains("identity mismatch") || e.contains("externally")),
            "{errs:?}"
        );
        assert!(target_a.is_dir(), "已 applied 后外部替换必须保留");
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_b1_final_check_before_finish_hook_detects_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let digest_a = source_digest_of_repo(home, "pkg-a").unwrap();
        let digest_b = source_digest_of_repo(home, "pkg-b").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &digest_a,
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::Shared,
            &repo_b,
            &digest_b,
        )
        .unwrap();
        let errs = disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        let target_a = Scope::Shared.dir(home).join("pkg-a");
        let keep_a = Scope::Shared.dir(home).join("pkg-a-hook-keep");
        let hook_target = target_a.clone();
        let hook_keep = keep_a.clone();
        let hook_repo = repo_a.clone();
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(&hook_target, &hook_keep).unwrap();
                package::copy_package(&hook_repo, &hook_target).unwrap();
            }));
        });
        let errs = rebuild_all_deployments_engine(home, &conn, false);
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            errs.iter().any(|e| e.contains("identity mismatch")),
            "{errs:?}"
        );
        assert!(target_a.is_dir(), "最终提交前外部替换目录必须保留");
        assert_ne!(
            deploy::target_fs_identity(&keep_a),
            deploy::target_fs_identity(&target_a)
        );
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_m1_disable_require_present_preserves_missing_target_after_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let digest_a = source_digest_of_repo(home, "pkg-a").unwrap();
        let digest_b = source_digest_of_repo(home, "pkg-b").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &digest_a,
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::Shared,
            &repo_b,
            &digest_b,
        )
        .unwrap();
        let target_a = Scope::Shared.dir(home).join("pkg-a");
        let target_b = Scope::Shared.dir(home).join("pkg-b");
        let hook_target = target_a.clone();
        TOGGLE_BEFORE_UNDEPLOY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |ext: &str| {
                if ext == "skill-pkg-a" {
                    std::fs::remove_dir_all(&hook_target).unwrap();
                }
            }));
        });
        let errs = disable_all_deployments_engine(home, &conn, false);
        TOGGLE_BEFORE_UNDEPLOY_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            errs.iter()
                .any(|e| e.contains("planned target disappeared")),
            "{errs:?}"
        );
        assert!(!target_a.exists(), "回滚不得重建用户已删除的目录");
        assert!(target_b.is_dir());
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .is_some());
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-b")
            .unwrap()
            .is_some());
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_none());
        assert!(dao::list_disabled_deployments_conn(&conn)
            .unwrap()
            .is_empty());
        assert!(crate::database::dao::agent_tool::get_tool_enabled_conn(
            &conn,
            "antigravity"
        ));
    }

    fn seed_disable_rollback_fixture(
        home: &Path,
        conn: &Connection,
    ) -> (PathBuf, PathBuf, PathBuf) {
        make_repo_skill(home, "pkg-a", "A1");
        make_repo_skill(home, "pkg-b", "B1");
        let repo_a = home.join(".tuvis/skills/pkg-a");
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let digest_a = source_digest_of_repo(home, "pkg-a").unwrap();
        let digest_b = source_digest_of_repo(home, "pkg-b").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo_a,
            &digest_a,
        )
        .unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-b",
            "pkg-b",
            Scope::Shared,
            &repo_b,
            &digest_b,
        )
        .unwrap();
        let rec_a = dao::get_deployment_conn(conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        let rec_b = dao::get_deployment_conn(conn, "skill-pkg-b")
            .unwrap()
            .unwrap();
        let target_a = PathBuf::from(&rec_a.target_key);
        let target_b = PathBuf::from(&rec_b.target_key);
        let backup_dir = deploy::work_root(home)
            .join("tool-disabled")
            .join("rollback-fixture");
        std::fs::create_dir_all(&backup_dir).unwrap();
        let backup_a = backup_dir.join("a");
        let backup_b = backup_dir.join("b");
        package::copy_package(&repo_a, &backup_a).unwrap();
        package::copy_package(&repo_b, &backup_b).unwrap();
        // A 已在本禁用批次中完成撤销（无账本/目标），B 尚未触碰
        dao::delete_deployment_tx(conn, "skill-pkg-a").unwrap();
        std::fs::remove_dir_all(&target_a).unwrap();
        let records = vec![
            dao::DisabledDeploymentRecord {
                extension_id: "skill-pkg-a".into(),
                scope: rec_a.scope.clone(),
                target_key: rec_a.target_key.clone(),
                source_digest: rec_a.source_digest.clone(),
                deployed_digest: rec_a.deployed_digest.clone(),
                revision: rec_a.revision,
                assignment_enabled: true,
                assignment_link_status: "managed".into(),
                backup_path: Some(backup_a.to_string_lossy().to_string()),
                target_missing_before: false,
            },
            dao::DisabledDeploymentRecord {
                extension_id: "skill-pkg-b".into(),
                scope: rec_b.scope.clone(),
                target_key: rec_b.target_key.clone(),
                source_digest: rec_b.source_digest.clone(),
                deployed_digest: rec_b.deployed_digest.clone(),
                revision: rec_b.revision,
                assignment_enabled: true,
                assignment_link_status: "managed".into(),
                backup_path: Some(backup_b.to_string_lossy().to_string()),
                target_missing_before: false,
            },
        ];
        dao::replace_disabled_deployments_tx(conn, &records).unwrap();
        dao::save_toggle_job_conn(conn, false, "rollback").unwrap();
        (repo_a, target_a, target_b)
    }

    #[test]
    fn agy_actions_m2_disable_rollback_final_check_detects_redeployed_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let (repo_a, target_a, _) = seed_disable_rollback_fixture(home, &conn);
        let keep_a = Scope::Shared.dir(home).join("pkg-a-rollback-keep");
        let hook_target = target_a.clone();
        let hook_keep = keep_a.clone();
        let hook_repo = repo_a.clone();
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(&hook_target, &hook_keep).unwrap();
                package::copy_package(&hook_repo, &hook_target).unwrap();
            }));
        });
        let errs = finish_disable_rollback_engine(home, &conn);
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            errs.iter().any(|e| e.contains("identity mismatch")),
            "{errs:?}"
        );
        assert!(target_a.is_dir(), "外部同摘要替换必须保留");
        assert_ne!(
            deploy::target_fs_identity(&keep_a),
            deploy::target_fs_identity(&target_a)
        );
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
        // 续办回滚同样必须拒绝外部替换，不得将外部目录认领后清理快照
        let resume = recover_toggle_job_engine(home, &conn, false);
        assert!(
            resume.iter().any(|e| e.contains("identity mismatch")),
            "{resume:?}"
        );
        assert!(target_a.is_dir());
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_m2_disable_rollback_final_check_detects_untouched_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let (repo_a, target_a, target_b) = seed_disable_rollback_fixture(home, &conn);
        let repo_b = home.join(".tuvis/skills/pkg-b");
        let keep_b = Scope::Shared.dir(home).join("pkg-b-rollback-keep");
        let hook_target = target_b.clone();
        let hook_keep = keep_b.clone();
        let hook_repo = repo_b.clone();
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(&hook_target, &hook_keep).unwrap();
                package::copy_package(&hook_repo, &hook_target).unwrap();
            }));
        });
        let errs = finish_disable_rollback_engine(home, &conn);
        TOGGLE_BEFORE_FINISH_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            errs.iter().any(|e| e.contains("identity mismatch")),
            "{errs:?}"
        );
        assert!(target_a.is_dir());
        assert!(target_b.is_dir(), "未触碰项外部替换同样必须保留");
        assert_ne!(
            deploy::target_fs_identity(&keep_b),
            deploy::target_fs_identity(&target_b)
        );
        let _ = repo_a;
        assert_eq!(dao::list_disabled_deployments_conn(&conn).unwrap().len(), 2);
        assert!(dao::get_toggle_job_conn(&conn).unwrap().is_some());
    }

    #[test]
    fn agy_actions_b3_state_readback_reports_same_digest_identity_replacement() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo = home.join(".tuvis/skills/pkg-a");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo,
            &digest,
        )
        .unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        let keep = Scope::Shared.dir(home).join("pkg-a-state-keep");
        std::fs::rename(&target, &keep).unwrap();
        package::copy_package(&repo, &target).unwrap();
        assert_ne!(
            deploy::target_fs_identity(&keep),
            deploy::target_fs_identity(&target)
        );
        let rec = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        let st = deployment_state(&conn, home, &rec, SourceDigest::Present(&digest));
        assert!(st.external_modified && st.conflict, "{st:?}");
        let report =
            sync_assigned_after_repo_update_engine_filtered(home, &conn, false, None, true);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.extension_id == "skill-pkg-a" && i.state == "conflict"),
            "{report:?}"
        );
    }

    #[test]
    fn agy_actions_m1_identity_unavailable_or_legacy_reports_conflict_and_blocks_sync() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let repo = home.join(".tuvis/skills/pkg-a");
        let digest = source_digest_of_repo(home, "pkg-a").unwrap();
        deploy_assign(
            home,
            &conn,
            "skill-pkg-a",
            "pkg-a",
            Scope::Shared,
            &repo,
            &digest,
        )
        .unwrap();
        // 缺失身份 → 冲突且显式同步不假成功
        conn.execute(
            "DELETE FROM antigravity_deployment_identities WHERE extension_id = 'skill-pkg-a'",
            [],
        )
        .unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .unwrap();
        let st = deployment_state(&conn, home, &rec, SourceDigest::Present(&digest));
        assert!(st.external_modified && st.conflict, "{st:?}");
        let report =
            sync_assigned_after_repo_update_engine_filtered(home, &conn, false, None, true);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.extension_id == "skill-pkg-a" && i.state == "conflict"),
            "{report:?}"
        );
        let rev = current_revision(&conn, "skill-pkg-a", &digest).unwrap();
        let action_report = execute_action_engine(
            home,
            &conn,
            &Action::Sync {
                id: "skill-pkg-a".into(),
                revision: rev,
            },
            false,
        )
        .unwrap();
        assert!(action_report.synced.is_empty(), "{action_report:?}");
        assert!(
            action_report
                .issues
                .iter()
                .any(|i| i.code == "ANTIGRAVITY_DEPLOY_CONFLICT"),
            "{action_report:?}"
        );
        // 旧格式身份同样不可核验，且冲突说明准确
        conn.execute(
            "INSERT OR REPLACE INTO antigravity_deployment_identities
             (extension_id, target_identity) VALUES ('skill-pkg-a', 'created:12345')",
            [],
        )
        .unwrap();
        let st = deployment_state(&conn, home, &rec, SourceDigest::Present(&digest));
        assert!(
            st.external_modified && st.conflict && st.identity_unverified,
            "{st:?}"
        );
        let report =
            sync_assigned_after_repo_update_engine_filtered(home, &conn, false, None, true);
        assert!(
            report.issues.iter().any(|i| i.extension_id == "skill-pkg-a"
                && i.message.contains("ownership identity cannot be verified")),
            "{report:?}"
        );
        // 目标摘要也变化且身份不可核验（源未变）仍必须是冲突
        std::fs::write(
            Scope::Shared.dir(home).join("pkg-a/references/probe.txt"),
            "EXTERNAL",
        )
        .unwrap();
        let st = deployment_state(&conn, home, &rec, SourceDigest::Present(&digest));
        assert!(
            st.external_modified && st.conflict && st.identity_unverified,
            "{st:?}"
        );
    }

    #[test]
    fn agy_actions_f2_disable_allows_missing_repo_source_with_list_revision() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let list = list_repo_sources(home, &conn);
        let item = list.iter().find(|s| s.id == "skill-pkg-a").unwrap();
        execute_action_engine(
            home,
            &conn,
            &Action::Assign {
                id: "skill-pkg-a".into(),
                scope: Scope::Shared,
                revision: item.revision.clone(),
            },
            false,
        )
        .unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        assert!(target.is_dir());
        // 删除仓库源，模拟源缺失
        std::fs::remove_dir_all(home_skills(home).join("pkg-a")).unwrap();
        let list_missing = list_repo_sources(home, &conn);
        let item_missing = list_missing.iter().find(|s| s.id == "skill-pkg-a").unwrap();
        assert!(item_missing.source_missing);
        assert!(item_missing.managed);
        assert!(!item_missing.external_modified);

        // 用列表回读到的 revision 撤销受管副本应成功
        let report = execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: "skill-pkg-a".into(),
                revision: item_missing.revision.clone(),
            },
            false,
        )
        .unwrap();
        assert!(
            report.synced.contains(&"skill-pkg-a".to_string()),
            "{report:?}"
        );
        assert!(!target.exists(), "受管目标应被安全撤销");
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .is_none());
    }

    #[test]
    fn agy_actions_f2_disable_missing_source_still_protects_external_edit() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-a", "A1");
        let list = list_repo_sources(home, &conn);
        let item = list.iter().find(|s| s.id == "skill-pkg-a").unwrap();
        execute_action_engine(
            home,
            &conn,
            &Action::Assign {
                id: "skill-pkg-a".into(),
                scope: Scope::Shared,
                revision: item.revision.clone(),
            },
            false,
        )
        .unwrap();
        let target = Scope::Shared.dir(home).join("pkg-a");
        // 删除仓库源，同时外部修改受管目标
        std::fs::remove_dir_all(home_skills(home).join("pkg-a")).unwrap();
        std::fs::write(target.join("references/probe.txt"), "EXTERNAL").unwrap();
        let list_missing = list_repo_sources(home, &conn);
        let item_missing = list_missing.iter().find(|s| s.id == "skill-pkg-a").unwrap();
        assert!(item_missing.external_modified);

        let err = execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: "skill-pkg-a".into(),
                revision: item_missing.revision.clone(),
            },
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("CONFLICT") || err.contains("modified"),
            "{err}"
        );
        assert!(target.is_dir(), "外部修改目标必须保留");
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-a")
            .unwrap()
            .is_some());
    }

    #[test]
    fn agy_r3_g05_disable_missing_source_without_deployment_does_not_reread_or_panic() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        // 部署记录不存在，且首次读取时仓库源也不存在；模拟首次失败后源被恢复。
        AFTER_DISABLE_REPO_STATE_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(|h_path: &Path, name: &str| {
                make_repo_skill(h_path, name, "APPEARED_LATER");
            }));
        });
        let err = execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: "skill-pkg-g05".into(),
                revision: "agrev-stale".into(),
            },
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("ANTIGRAVITY_REVISION_STALE")
                || err.contains("ANTIGRAVITY_DEPLOY_MISSING"),
            "unexpected error: {err}"
        );
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-g05")
            .unwrap()
            .is_none());
    }

    #[test]
    fn agy_r4_h06_disable_without_deployment_returns_stale_or_missing_not_source_corrupt() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        // 1) 源存在但未部署
        make_repo_skill(home, "pkg-h06-present", "P1");
        let err1 = execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: "skill-pkg-h06-present".into(),
                revision: "agrev-old".into(),
            },
            false,
        )
        .unwrap_err();
        assert!(
            err1.contains("ANTIGRAVITY_REVISION_STALE")
                || err1.contains("ANTIGRAVITY_DEPLOY_MISSING"),
            "{err1}"
        );
        // 2) 源缺失且未部署
        let err2 = execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: "skill-pkg-h06-missing".into(),
                revision: "agrev-old".into(),
            },
            false,
        )
        .unwrap_err();
        assert!(
            err2.contains("ANTIGRAVITY_REVISION_STALE")
                || err2.contains("ANTIGRAVITY_DEPLOY_MISSING"),
            "{err2}"
        );
        assert!(!err2.contains("ANTIGRAVITY_REPO_SKILL_MISSING"), "{err2}");
    }

    #[test]
    fn agy_r4_h05_committed_cleanup_failure_surfaces_warning_in_sync_report() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_repo_skill(home, "pkg-h05", "H05V1");
        let item = list_repo_sources(home, &conn)
            .into_iter()
            .find(|s| s.id == "skill-pkg-h05")
            .unwrap();
        execute_action_engine(
            home,
            &conn,
            &Action::Assign {
                id: "skill-pkg-h05".into(),
                scope: Scope::Shared,
                revision: item.revision.clone(),
            },
            false,
        )
        .unwrap();

        let item2 = list_repo_sources(home, &conn)
            .into_iter()
            .find(|s| s.id == "skill-pkg-h05")
            .unwrap();
        // 撤销已提交后清理隔离备份时注入原地修改
        deploy::set_after_quarantine_move_hook_for_test(|_orig, trash| {
            std::fs::write(trash.join("references/probe.txt"), "H05_UNIQUE").unwrap();
        });
        let report = execute_action_engine(
            home,
            &conn,
            &Action::Disable {
                id: "skill-pkg-h05".into(),
                revision: item2.revision,
            },
            false,
        )
        .unwrap();
        assert_eq!(report.synced, vec!["skill-pkg-h05".to_string()]);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.code == "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE"
                    && i.state == "cleanup_residue"
                    && i.message.contains("skill-pkg-h05")),
            "expected cleanup residue warning in report.issues: {report:?}"
        );
        assert!(dao::get_deployment_conn(&conn, "skill-pkg-h05")
            .unwrap()
            .is_none());
    }

    #[test]
    fn agy_r8_l06_execute_action_engine_locked_persists_cleanup_warnings() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let conn = mem();

        let skill_dir = home_skills(home).join("pkg-l06");
        std::fs::create_dir_all(skill_dir.join("references")).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "# L06\n").unwrap();
        std::fs::write(skill_dir.join("references/probe.txt"), "L06").unwrap();

        let item = list_repo_sources(home, &conn)
            .into_iter()
            .find(|s| s.id == "skill-pkg-l06")
            .unwrap();
        execute_action_engine_locked(
            home,
            &conn,
            &Action::Assign {
                id: "skill-pkg-l06".into(),
                scope: Scope::Shared,
                revision: item.revision.clone(),
            },
            false,
        )
        .unwrap();

        let item2 = list_repo_sources(home, &conn)
            .into_iter()
            .find(|s| s.id == "skill-pkg-l06")
            .unwrap();
        deploy::set_after_quarantine_move_hook_for_test(|_orig, trash| {
            std::fs::write(trash.join("references/probe.txt"), "L06_RESIDUE").unwrap();
        });
        let report = execute_action_engine_locked(
            home,
            &conn,
            &Action::Disable {
                id: "skill-pkg-l06".into(),
                revision: item2.revision,
            },
            false,
        )
        .unwrap();
        assert!(!report.cleanup_warnings.is_empty());

        let persisted = dao::list_cleanup_warnings_conn(&conn).unwrap();
        assert!(
            persisted.iter().any(|w| w.extension_id == "skill-pkg-l06"),
            "execute_action_prod / execute_action_engine_locked must persist cleanup warnings to SQLite"
        );
    }
}
