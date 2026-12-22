//! Antigravity 预设作用域与事务化应用/恢复（R2 / R4）。
//!
//! - 保存作用域映射：`antigravity_preset_scopes`
//! - 应用：先预检全部资源/作用域/目标冲突；持久化基底完整部署与恢复备份；
//!   每步先写进度日志再动作；任一步失败按逆序恢复本次改变；MCP 与 Skill 统一回滚；
//! - 恢复默认：按基底完整记录还原原作用域与缺失技能，MCP 仅恢复未发生外部修改的原文件；
//!   恢复未完成时绝不销毁基底快照。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{deploy, package, Scope};
use crate::database::dao::antigravity as dao;
use crate::services::mcp::antigravity as ag_mcp;

pub use dao::get_preset_scope_conn as get_scope;

const TOOL: &str = "antigravity";

/// 解析作用域：请求优先，否则继承既有部署；两者皆无报错。
pub fn resolve_scope(requested: Option<Scope>, current: Option<Scope>) -> Result<Scope, String> {
    requested.or(current).ok_or_else(|| {
        "ANTIGRAVITY_SCOPE_REQUIRED: legacy preset item requires scope selection".to_string()
    })
}

/// 保存/更新预设的作用域选择（给定资源必须显式提供 scope 或已有部署记录可继承）。
pub fn save_preset_scope(
    conn: &Connection,
    preset_id: &str,
    extension_id: &str,
    requested: Option<Scope>,
) -> Result<Scope, String> {
    let current = dao::get_deployment_conn(conn, extension_id)
        .map_err(|e| e.to_string())?
        .and_then(|d| scope_from_str(&d.scope));
    let scope = resolve_scope(requested, current)?;
    dao::set_preset_scope_conn(conn, preset_id, extension_id, scope.as_str())
        .map_err(|e| e.to_string())?;
    Ok(scope)
}

fn scope_from_str(s: &str) -> Option<Scope> {
    match s {
        "shared" => Some(Scope::Shared),
        "cliOnly" => Some(Scope::CliOnly),
        _ => None,
    }
}

fn repo_skill_path(home: &Path, name: &str) -> PathBuf {
    home.join(".tuvis").join("skills").join(name)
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

fn run_token(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    super::fs_token(prefix, &format!("{nanos}:{}", std::process::id()))
}

#[cfg(test)]
thread_local! {
    static BEFORE_BASE_MCP_BACKUP_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(&Path)>>> =
        const { std::cell::RefCell::new(None) };
    static BEFORE_RUN_MCP_BACKUP_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(&Path)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_before_base_mcp_backup_hook(path: &Path) {
    BEFORE_BASE_MCP_BACKUP_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().as_mut() {
            f(path);
        }
    });
}

#[cfg(test)]
fn run_before_run_mcp_backup_hook(mcp_path: &Path) {
    BEFORE_RUN_MCP_BACKUP_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().as_mut() {
            f(mcp_path);
        }
    });
}

#[cfg(test)]
thread_local! {
    static PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(&str)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_preset_before_disable_undeploy_hook(ext_id: &str) {
    PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().as_mut() {
            f(ext_id);
        }
    });
}

#[cfg(test)]
thread_local! {
    static AFTER_MISSING_TARGET_PRESTATE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_after_missing_target_prestate_hook() {
    AFTER_MISSING_TARGET_PRESTATE_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().take() {
            f();
        }
    });
}

#[derive(Debug, Clone)]
enum TargetPrestate {
    Missing,
    Present { backup: String },
}

impl TargetPrestate {
    fn missing(&self) -> bool {
        matches!(self, TargetPrestate::Missing)
    }
    fn backup(&self) -> Option<String> {
        match self {
            TargetPrestate::Missing => None,
            TargetPrestate::Present { backup } => Some(backup.clone()),
        }
    }
}

/// 单次探测并备份目标：缺失/存在结论与备份来源同源，避免两次读取之间外部重建被误判。
fn backup_target_before(
    home: &Path,
    run_dir: &Path,
    ext_id: &str,
    target: &Path,
    expected_digest: &str,
) -> Result<TargetPrestate, String> {
    let _ = home;
    match target_digest(target)? {
        None => {
            #[cfg(test)]
            run_after_missing_target_prestate_hook();
            Ok(TargetPrestate::Missing)
        }
        Some(actual) => {
            if actual != expected_digest {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: target externally modified; preserving".into(),
                );
            }
            let dest = run_dir.join(super::fs_token("before", ext_id));
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            package::copy_package(target, &dest)?;
            Ok(TargetPrestate::Present {
                backup: dest.to_string_lossy().to_string(),
            })
        }
    }
}

fn mcp_source_patch(home: &Path, name: &str) -> Result<ag_mcp::EditPatch, String> {
    let path = home.join(".tuvis").join("mcp").join(format!("{name}.json"));
    let bytes = std::fs::read(&path)
        .map_err(|_| format!("ANTIGRAVITY_MCP_INVALID_SERVER: SSOT config missing: {name}"))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "ANTIGRAVITY_MCP_UTF8: SSOT config is not UTF-8".to_string())?;
    let root = ag_mcp::parse_root(text)?;
    let obj = root
        .as_object()
        .ok_or_else(|| "ANTIGRAVITY_MCP_ROOT_TYPE: SSOT root not object".to_string())?;
    let str_of = |k: &str| obj.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let args = obj.get("args").and_then(|v| v.as_array()).map(|a| {
        a.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect::<Vec<_>>()
    });
    let map_of = |k: &str| {
        obj.get(k).and_then(|v| v.as_object()).map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect::<BTreeMap<_, _>>()
        })
    };
    let patch = ag_mcp::EditPatch {
        command: str_of("command"),
        args,
        env: map_of("env"),
        cwd: str_of("cwd"),
        server_url: str_of("serverUrl"),
        url: str_of("url"),
        headers: map_of("headers"),
        remove_env: None,
        remove_headers: None,
    };
    if patch.command.is_none() && patch.server_url.is_none() && patch.url.is_none() {
        return Err(
            "ANTIGRAVITY_MCP_MISSING_TRANSPORT: SSOT server needs command or serverUrl/url".into(),
        );
    }
    Ok(patch)
}

#[derive(Debug, Clone)]
struct SkillPlan {
    extension_id: String,
    name: String,
    source: PathBuf,
    source_digest: String,
    scope: Scope,
    current: Option<dao::DeploymentRecord>,
    action: SkillAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SkillAction {
    NoOp,
    Deploy,
    Migrate,
}

#[derive(Debug, Clone)]
struct McpPlan {
    extension_id: String,
    name: String,
    op: Option<ag_mcp::McpOp>,
    /// 旧预设接管项退出（不属于当前预设条目）
    exit: bool,
}

#[derive(Debug, Clone)]
struct PresetPlan {
    skills: Vec<SkillPlan>,
    disable_skills: Vec<dao::DeploymentRecord>,
    /// 停用前目标实际缺失状态（按预览/计划固定，执行不得将其重新解释为普通受管目标）
    disable_skill_missing: BTreeMap<String, bool>,
    mcp: Vec<McpPlan>,
    antigravity_scopes: BTreeMap<String, String>,
}

fn verify_apply_skill_final_states(
    home: &Path,
    conn: &Connection,
    plan: &PresetPlan,
) -> Result<(), String> {
    for skill in &plan.skills {
        let target = skill.scope.dir(home).join(&skill.name);
        match skill.action {
            SkillAction::NoOp => {
                let expected = skill.current.as_ref().ok_or_else(|| {
                    "ANTIGRAVITY_DEPLOY_CONFLICT: NoOp skill missing prestate; preserved"
                        .to_string()
                })?;
                let rec = dao::get_deployment_conn(conn, &skill.extension_id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| {
                        format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: NoOp skill record missing at commit: {}",
                            skill.extension_id
                        )
                    })?;
                let actual = target_digest(Path::new(&expected.target_key))?;
                if rec.scope != expected.scope
                    || rec.target_key != expected.target_key
                    || rec.deployed_digest != expected.deployed_digest
                    || actual.as_deref() != Some(expected.deployed_digest.as_str())
                {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: NoOp skill changed before commit: {}",
                        skill.extension_id
                    ));
                }
            }
            _ => {
                let rec = dao::get_deployment_conn(conn, &skill.extension_id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| {
                        format!(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: skill record missing before commit: {}",
                            skill.extension_id
                        )
                    })?;
                let actual = target_digest(&target)?;
                if rec.scope != skill.scope.as_str()
                    || rec.target_key != target.to_string_lossy()
                    || rec.deployed_digest != skill.source_digest
                    || actual.as_deref() != Some(skill.source_digest.as_str())
                {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: skill final state mismatch before commit: {}",
                        skill.extension_id
                    ));
                }
                if matches!(skill.action, SkillAction::Migrate) {
                    if let Some(prev) = &skill.current {
                        let old = PathBuf::from(&prev.target_key);
                        if old != target && target_digest(&old)?.is_some() {
                            return Err(format!(
                                "ANTIGRAVITY_DEPLOY_CONFLICT: migrated skill old target reoccupied before commit: {}",
                                skill.extension_id
                            ));
                        }
                    }
                }
            }
        }
    }
    for disabled in &plan.disable_skills {
        if dao::get_deployment_conn(conn, &disabled.extension_id)
            .map_err(|e| e.to_string())?
            .is_some()
        {
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: disabled skill still deployed before commit: {}",
                disabled.extension_id
            ));
        }
        if target_digest(Path::new(&disabled.target_key))?.is_some() {
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: disabled skill target occupied before commit: {}",
                disabled.extension_id
            ));
        }
    }
    Ok(())
}

fn verify_restore_skill_final_states(
    _home: &Path,
    conn: &Connection,
    analysis: &RestoreAnalysis,
) -> Result<(), String> {
    let base_ids: BTreeSet<&str> = analysis
        .base
        .iter()
        .map(|b| b.extension_id.as_str())
        .collect();
    for b in &analysis.base {
        let rec = dao::get_deployment_conn(conn, &b.extension_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: base skill missing before restore commit: {}",
                    b.extension_id
                )
            })?;
        let actual = target_digest(Path::new(&b.target_key))?;
        if rec.scope != b.scope
            || rec.target_key != b.target_key
            || rec.deployed_digest != b.deployed_digest
            || actual.as_deref() != Some(b.deployed_digest.as_str())
        {
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: base skill final state mismatch before restore commit: {}",
                b.extension_id
            ));
        }
    }
    for cur in &analysis.current {
        if base_ids.contains(cur.extension_id.as_str()) {
            if let Some(base_hit) = analysis
                .base
                .iter()
                .find(|b| b.extension_id == cur.extension_id)
            {
                if cur.target_key != base_hit.target_key
                    && target_digest(Path::new(&cur.target_key))?.is_some()
                {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: migrated skill old target reoccupied before restore commit: {}",
                        cur.extension_id
                    ));
                }
            }
            continue;
        }
        if dao::get_deployment_conn(conn, &cur.extension_id)
            .map_err(|e| e.to_string())?
            .is_some()
        {
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: restored skill still deployed before restore commit: {}",
                cur.extension_id
            ));
        }
        if target_digest(Path::new(&cur.target_key))?.is_some() {
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: restored skill target occupied before restore commit: {}",
                cur.extension_id
            ));
        }
    }
    Ok(())
}

fn verify_restore_mcp_final_state(home: &Path, analysis: &RestoreAnalysis) -> Result<(), String> {
    let Some(m) = &analysis.base_mcp else {
        return Ok(());
    };
    let rev = ag_mcp::read_revision_result(&ag_mcp::config_path(home))?;
    let ok = if m.original_existed {
        rev.exists && !m.original_sha.is_empty() && rev.sha256 == m.original_sha
    } else {
        !rev.exists
    };
    if !ok {
        return Err(
            "ANTIGRAVITY_MCP_STALE_REVISION: MCP changed before restore commit; preserving".into(),
        );
    }
    Ok(())
}

fn ensure_no_toggle_job(conn: &Connection) -> Result<(), String> {
    match dao::get_toggle_job_conn(conn) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(
            "ANTIGRAVITY_TOOL_TOGGLE_PENDING: unfinished tool toggle requires recovery first; zero writes"
                .into(),
        ),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OriginalMcpServerState {
    Absent,
    Disabled,
    Enabled,
}

fn base_mcp_original_server_state(
    home: &Path,
    base: &dao::BaseMcpRecord,
    name: &str,
) -> Result<OriginalMcpServerState, String> {
    if !base.original_existed {
        return Ok(OriginalMcpServerState::Absent);
    }
    if base.original_sha.is_empty() {
        return Err(
            "ANTIGRAVITY_MCP_STALE_REVISION: MCP base original digest missing; preserving snapshot"
                .into(),
        );
    }
    let backup = base
        .backup_path
        .as_deref()
        .map(Path::new)
        .filter(|p| deploy::managed_work_path(home, p) && p.is_file())
        .ok_or_else(|| {
            "ANTIGRAVITY_MCP_STALE_REVISION: MCP base original backup missing; preserving snapshot"
                .to_string()
        })?;
    let bytes = std::fs::read(backup)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: MCP base backup read failed: {e}"))?;
    if ag_mcp::sha256_hex(&bytes) != base.original_sha {
        return Err(
            "ANTIGRAVITY_MCP_STALE_REVISION: MCP base original backup digest mismatch; preserving snapshot"
                .into(),
        );
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "ANTIGRAVITY_MCP_UTF8: MCP base backup is not UTF-8".to_string())?;
    let root = ag_mcp::parse_root(text)?;
    let entry = root
        .get("mcpServers")
        .and_then(|v| v.as_object())
        .and_then(|m| m.get(name));
    Ok(match entry {
        None => OriginalMcpServerState::Absent,
        Some(v) => {
            if v.get("disabled").and_then(|d| d.as_bool()).unwrap_or(false) {
                OriginalMcpServerState::Disabled
            } else {
                OriginalMcpServerState::Enabled
            }
        }
    })
}

fn compute_preset_mcp_owned_names(
    home: &Path,
    plan: &PresetPlan,
    base: Option<&dao::BaseMcpRecord>,
) -> Result<Vec<String>, String> {
    let non_exit: Vec<&McpPlan> = plan.mcp.iter().filter(|m| !m.exit).collect();
    if non_exit.is_empty() {
        return Ok(Vec::new());
    }
    let base = base.ok_or_else(|| {
        "ANTIGRAVITY_DEPLOY_CONFLICT: MCP base record missing while computing ownership".to_string()
    })?;
    let path = ag_mcp::config_path(home);
    let final_root = match ag_mcp::read_config_bytes_strict(&path)? {
        None => None,
        Some(bytes) => {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| "ANTIGRAVITY_MCP_UTF8: final MCP config is not UTF-8".to_string())?;
            Some(ag_mcp::parse_root(text)?)
        }
    };
    let servers = final_root
        .as_ref()
        .and_then(|root| root.get("mcpServers"))
        .and_then(|v| v.as_object());
    let mut owned = Vec::new();
    for m in non_exit {
        let original = base_mcp_original_server_state(home, base, &m.name)?;
        let final_entry = servers.and_then(|s| s.get(&m.name));
        let is_owned = match original {
            OriginalMcpServerState::Absent => final_entry.is_some(),
            OriginalMcpServerState::Disabled => final_entry
                .is_some_and(|e| !e.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false)),
            OriginalMcpServerState::Enabled => false,
        };
        if is_owned {
            owned.push(m.name.clone());
        }
    }
    Ok(owned)
}

fn load_preset_plan(
    home: &Path,
    conn: &Connection,
    preset_id: &str,
) -> Result<(PresetPlan, Option<ag_mcp::McpFileRevision>), String> {
    let preset = crate::database::dao::preset::get_preset_conn(conn, preset_id)
        .ok_or_else(|| format!("ANTIGRAVITY_PRESET_NOT_FOUND: preset missing: {preset_id}"))?;
    if preset.scope == "tool" && preset.bound_tool.as_deref() != Some(TOOL) {
        return Err(format!(
            "ANTIGRAVITY_PRESET_BOUND_CONFLICT: preset {} not bound to antigravity",
            preset.name
        ));
    }
    let items = crate::database::dao::preset::get_preset_items_conn_checked(conn, preset_id)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: preset read failed: {e}"))?;
    let scope_map: BTreeMap<String, String> = dao::list_preset_scopes_conn(conn, preset_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .collect();
    let mut seen = BTreeSet::new();
    for (ext_id, kind) in &items {
        if !seen.insert(ext_id.clone()) {
            return Err(format!(
                "ANTIGRAVITY_PRESET_KIND_UNSUPPORTED: duplicate item {ext_id}"
            ));
        }
        match kind.as_str() {
            "skill" | "mcp" => {}
            _ => {
                return Err(format!(
                    "ANTIGRAVITY_PRESET_KIND_UNSUPPORTED: kind {kind} is read-only / unsupported; zero writes"
                ))
            }
        }
    }
    let current = dao::list_deployments_conn(conn).map_err(|e| e.to_string())?;
    let mut skill_plans = Vec::new();
    let mut mcp_plans = Vec::new();
    let mut preset_skill_ids: BTreeSet<String> = BTreeSet::new();
    let mut out_scopes = BTreeMap::new();
    let mcp_path = ag_mcp::config_path(home);
    let mut mcp_revision: Option<ag_mcp::McpFileRevision> = None;
    let mut mcp_view: Option<serde_json::Value> = None;

    for (ext_id, kind) in &items {
        if kind == "skill" {
            let name = ext_id
                .strip_prefix("skill-")
                .filter(|n| !n.is_empty())
                .ok_or_else(|| format!("ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {ext_id}"))?;
            let source = repo_skill_path(home, name);
            let source_digest = package::digest_package(&source)
                .map_err(|e| format!("ANTIGRAVITY_REPO_SKILL_MISSING: {name}: {e}"))?;
            let current_rec = current.iter().find(|d| &d.extension_id == ext_id).cloned();
            let current_scope = current_rec.as_ref().and_then(|d| scope_from_str(&d.scope));
            let requested = scope_map.get(ext_id).and_then(|s| scope_from_str(s));
            let scope = resolve_scope(requested, current_scope)?;
            out_scopes.insert(ext_id.clone(), scope.as_str().to_string());
            let target = scope.dir(home).join(name);
            let mut action = SkillAction::Deploy;
            if let Some(rec) = &current_rec {
                if rec.scope != scope.as_str() {
                    let old_target = PathBuf::from(&rec.target_key);
                    match target_digest(&old_target)? {
                        Some(d) if d == rec.deployed_digest => {}
                        _ => {
                            return Err(
                                "ANTIGRAVITY_SCOPE_MIGRATE_CONFLICT: old target missing/modified; preserving"
                                    .into(),
                            )
                        }
                    }
                    match target_digest(&target)? {
                        None => {}
                        Some(_) => {
                            return Err(
                                "ANTIGRAVITY_SCOPE_MIGRATE_CONFLICT: new scope target occupied; preserving"
                                    .into(),
                            )
                        }
                    }
                    action = SkillAction::Migrate;
                } else {
                    let actual = target_digest(&target)?;
                    if let Some(a) = &actual {
                        if a != &rec.deployed_digest {
                            return Err(
                                "ANTIGRAVITY_DEPLOY_CONFLICT: target externally modified; preserving"
                                    .into(),
                            );
                        }
                    } else if package::digest_package(&source).ok().as_deref()
                        != Some(rec.deployed_digest.as_str())
                    {
                        // 原目标已缺失且仓库不再保留原版本：无法保证失败/恢复时还原原状态。
                        return Err(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: recorded target missing and original version source unavailable; zero writes"
                                .into(),
                        );
                    }
                    if actual.as_deref() == Some(rec.deployed_digest.as_str())
                        && rec.source_digest == source_digest
                    {
                        action = SkillAction::NoOp;
                    }
                }
            } else if target_digest(&target)?.is_some() {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: target occupied by external resource; preserving"
                        .into(),
                );
            }
            preset_skill_ids.insert(ext_id.clone());
            skill_plans.push(SkillPlan {
                extension_id: ext_id.clone(),
                name: name.to_string(),
                source,
                source_digest,
                scope,
                current: current_rec,
                action,
            });
        } else if kind == "mcp" {
            let name = ext_id
                .strip_prefix("mcp-")
                .filter(|n| !n.is_empty())
                .ok_or_else(|| {
                    format!("ANTIGRAVITY_INVALID_MCP_NAME: bad mcp item id: {ext_id}")
                })?;
            if mcp_revision.is_none() {
                match ag_mcp::read_snapshot(&mcp_path) {
                    Ok((view, rev)) => {
                        mcp_view = Some(view);
                        mcp_revision = Some(rev);
                    }
                    Err(e) => return Err(e),
                }
            }
            let view = mcp_view.as_ref().and_then(|v| v.as_object());
            let existing = view.and_then(|m| m.get(name));
            let op = match existing {
                Some(server) => {
                    let valid = server
                        .get("valid")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                        && server
                            .get("configured")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                    if !valid {
                        return Err(format!(
                            "ANTIGRAVITY_MCP_INVALID_SERVER: existing server {name} is invalid; zero writes"
                        ));
                    }
                    let disabled = server
                        .get("disabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if disabled {
                        Some(ag_mcp::McpOp::Enable {
                            name: name.to_string(),
                        })
                    } else {
                        None
                    }
                }
                None => Some(ag_mcp::McpOp::Create {
                    name: name.to_string(),
                    server: mcp_source_patch(home, name)?,
                }),
            };
            mcp_plans.push(McpPlan {
                extension_id: ext_id.clone(),
                name: name.to_string(),
                op,
                exit: false,
            });
        }
    }

    // 切换预设：旧预设明确接管且新预设不再包含的 MCP 项按原始基底状态退出（移除/恢复禁用）。
    let base_mcp_record = dao::get_base_mcp_conn(conn, TOOL).map_err(|e| e.to_string())?;
    let owned_mcp_names =
        dao::get_preset_mcp_ownership_conn(conn, TOOL).map_err(|e| e.to_string())?;
    let preset_mcp_names: BTreeSet<String> = mcp_plans.iter().map(|m| m.name.clone()).collect();
    for name in owned_mcp_names {
        if preset_mcp_names.contains(&name) {
            continue;
        }
        let base = base_mcp_record.as_ref().ok_or_else(|| {
            "ANTIGRAVITY_DEPLOY_CONFLICT: MCP ownership record present without base snapshot; preserved"
                .to_string()
        })?;
        let original = base_mcp_original_server_state(home, base, &name)?;
        if mcp_view.is_none() {
            match ag_mcp::read_snapshot(&mcp_path) {
                Ok((view, rev)) => {
                    mcp_view = Some(view);
                    mcp_revision = Some(rev);
                }
                Err(e) => return Err(e),
            }
        }
        let view = mcp_view.as_ref().and_then(|v| v.as_object());
        let current = view.and_then(|m| m.get(&name));
        let exit_op = match original {
            OriginalMcpServerState::Absent => {
                if current.is_some() {
                    Some(ag_mcp::McpOp::Remove { name: name.clone() })
                } else {
                    None
                }
            }
            OriginalMcpServerState::Disabled => match current {
                Some(server) => {
                    let valid = server
                        .get("valid")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                        && server
                            .get("configured")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                    if !valid {
                        return Err(format!(
                            "ANTIGRAVITY_MCP_INVALID_SERVER: existing server {name} is invalid; zero writes"
                        ));
                    }
                    let already_disabled = server
                        .get("disabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if already_disabled {
                        None
                    } else {
                        Some(ag_mcp::McpOp::Disable { name: name.clone() })
                    }
                }
                None => None,
            },
            OriginalMcpServerState::Enabled => None,
        };
        mcp_plans.push(McpPlan {
            extension_id: format!("mcp-{name}"),
            name,
            op: exit_op,
            exit: true,
        });
    }
    // 停用不属于新预设的已部署技能：预检目标必须仍属于上次成功部署。
    let mut disable_skills = Vec::new();
    let mut disable_skill_missing = BTreeMap::new();
    for rec in &current {
        if preset_skill_ids.contains(&rec.extension_id) {
            continue;
        }
        let target = PathBuf::from(&rec.target_key);
        let missing = match target_digest(&target)? {
            None => {
                let name = rec
                    .extension_id
                    .strip_prefix("skill-")
                    .ok_or_else(|| format!("ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}", rec.extension_id))?;
                let repo_digest = package::digest_package(&repo_skill_path(home, name)).ok();
                if repo_digest.as_deref() != Some(rec.deployed_digest.as_str()) {
                    return Err(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: non-preset target missing and original version source unavailable; zero writes"
                            .into(),
                    );
                }
                true
            }
            Some(d) if d == rec.deployed_digest => false,
            _ => {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: non-preset deployment externally modified; preserving"
                        .into(),
                )
            }
        };
        disable_skill_missing.insert(rec.extension_id.clone(), missing);
        disable_skills.push(rec.clone());
    }
    // CR3：已有 MCP 基底时，任何新预设应用前必须确认当前 MCP 文件仍属于
    // 上次成功应用状态或原始基底状态；外部修改必须阻断，禁止新应用认领用户修改。
    if let Some(base_mcp) = base_mcp_record.as_ref() {
        let rev = ag_mcp::read_revision_result(&mcp_path)?;
        let current_sha = rev.exists.then_some(rev.sha256.as_str());
        let original_state = if base_mcp.original_existed {
            current_sha
                == (!base_mcp.original_sha.is_empty()).then_some(base_mcp.original_sha.as_str())
        } else {
            !rev.exists
        };
        let applied_state = if base_mcp.applied_sha.is_empty() {
            !rev.exists
        } else {
            current_sha == Some(base_mcp.applied_sha.as_str())
        };
        if !original_state && !applied_state {
            return Err(
                "ANTIGRAVITY_MCP_STALE_REVISION: external MCP modification detected before preset apply; preserving snapshot and zero writes"
                    .into(),
            );
        }
    }
    Ok((
        PresetPlan {
            skills: skill_plans,
            disable_skills,
            disable_skill_missing,
            mcp: mcp_plans,
            antigravity_scopes: out_scopes,
        },
        mcp_revision,
    ))
}

fn revision_target_state(path: &Path) -> serde_json::Value {
    match target_digest(path) {
        Ok(None) => serde_json::json!({"present": false}),
        Ok(Some(d)) => serde_json::json!({"present": true, "digest": d}),
        Err(e) => serde_json::json!({"error": e}),
    }
}

fn hash_revision_payload(payload: &serde_json::Value) -> Result<String, String> {
    let text = serde_json::to_string(payload)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: revision encode failed: {e}"))?;
    Ok(ag_mcp::sha256_hex(text.as_bytes()))
}

fn apply_plan_revision(
    home: &Path,
    conn: &Connection,
    preset_id: &str,
    plan: &PresetPlan,
    mcp_rev: Option<&ag_mcp::McpFileRevision>,
) -> Result<String, String> {
    let deployments = dao::list_deployments_conn(conn).map_err(|e| e.to_string())?;
    let base_deployments = dao::list_base_deployments_conn(conn).map_err(|e| e.to_string())?;
    let base_mcp = dao::get_base_mcp_conn(conn, TOOL).map_err(|e| e.to_string())?;
    let base_snapshot = crate::database::dao::base_snapshot::try_get_base_snapshot_conn(conn, TOOL)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: snapshot read failed: {e}"))?;
    let progress = dao::list_all_preset_progress_conn(conn, TOOL)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: progress read failed: {e}"))?;
    let current_mcp_rev = if !plan.mcp.is_empty() {
        ag_mcp::read_revision_result(&ag_mcp::config_path(home)).ok()
    } else {
        None
    };
    let skills: Vec<serde_json::Value> = plan
        .skills
        .iter()
        .map(|s| {
            serde_json::json!({
                "extensionId": s.extension_id,
                "name": s.name,
                "source": s.source.to_string_lossy(),
                "sourceDigest": s.source_digest,
                "scope": s.scope.as_str(),
                "action": format!("{:?}", s.action),
                "current": s.current,
                "currentTarget": revision_target_state(&PathBuf::from(
                    s.current.as_ref().map(|c| c.target_key.clone()).unwrap_or_default()
                )),
                "target": revision_target_state(&s.scope.dir(home).join(&s.name)),
            })
        })
        .collect();
    let disable_targets: Vec<serde_json::Value> = plan
        .disable_skills
        .iter()
        .map(|d| {
            serde_json::json!({
                "extensionId": d.extension_id,
                "plannedMissing": plan.disable_skill_missing.get(&d.extension_id),
                "target": revision_target_state(Path::new(&d.target_key)),
            })
        })
        .collect();
    let mcp: Vec<serde_json::Value> = plan
        .mcp
        .iter()
        .map(|m| {
            serde_json::json!({
                "extensionId": m.extension_id,
                "name": m.name,
                "op": format!("{:?}", m.op),
            })
        })
        .collect();
    let payload = serde_json::json!({
        "kind": "apply",
        "presetId": preset_id,
        "scopes": plan.antigravity_scopes,
        "skills": skills,
        "disableSkills": plan.disable_skills,
        "disableTargets": disable_targets,
        "mcp": mcp,
        "mcpRevision": mcp_rev,
        "currentMcpRevision": current_mcp_rev,
        "deployments": deployments,
        "baseDeployments": base_deployments,
        "baseMcp": base_mcp,
        "baseSnapshot": base_snapshot,
        "progress": progress,
    });
    hash_revision_payload(&payload)
}

fn compute_apply_plan_revision(
    home: &Path,
    conn: &Connection,
    preset_id: &str,
) -> Result<String, String> {
    let (plan, mcp_rev) = load_preset_plan(home, conn, preset_id)?;
    apply_plan_revision(home, conn, preset_id, &plan, mcp_rev.as_ref())
}

/// 预览与执行共享同一份差异计划，并返回绑定当前计划/状态的修订标识。
pub(crate) fn preview_apply_engine(
    home: &Path,
    conn: &Connection,
    preset_id: &str,
) -> Result<crate::services::preset::ApplyPreview, String> {
    if has_unfinished_preset_step(conn)? {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset steps require recovery before preview; no writes performed"
                .into(),
        );
    }
    let (plan, mcp_rev) = load_preset_plan(home, conn, preset_id)?;
    let revision = apply_plan_revision(home, conn, preset_id, &plan, mcp_rev.as_ref())?;
    let mut out = crate::services::preset::ApplyPreview::default();
    out.antigravity_scopes = plan.antigravity_scopes.clone();
    out.preview_revision = Some(revision);
    for s in &plan.skills {
        if s.action != SkillAction::NoOp {
            out.to_enable.push(s.extension_id.clone());
            let current_scope = s.current.as_ref().map(|c| c.scope.clone());
            let target_scope = s.scope.as_str().to_string();
            let affected_hosts =
                if current_scope.as_deref() == Some("shared") || target_scope == "shared" {
                    "app_and_cli".to_string()
                } else {
                    "cli_only".to_string()
                };
            out.antigravity_scope_changes
                .push(crate::services::preset::AntigravityScopeChange {
                    extension_id: s.extension_id.clone(),
                    kind: "skill".into(),
                    action: match s.action {
                        SkillAction::Deploy => "deploy".into(),
                        SkillAction::Migrate => "migrate".into(),
                        SkillAction::NoOp => "keep".into(),
                    },
                    current_scope,
                    target_scope: Some(target_scope),
                    affected_hosts,
                });
        }
    }
    for m in &plan.mcp {
        if let Some(op) = &m.op {
            let (action, current_scope, target_scope) = match op {
                ag_mcp::McpOp::Remove { .. } => ("remove", Some("shared".to_string()), None),
                ag_mcp::McpOp::Disable { .. } => {
                    out.to_disable.push(m.extension_id.clone());
                    ("disable", Some("shared".to_string()), None)
                }
                ag_mcp::McpOp::Create { .. } | ag_mcp::McpOp::Edit { .. } => {
                    out.to_enable.push(m.extension_id.clone());
                    ("create", None, Some("shared".to_string()))
                }
                ag_mcp::McpOp::Enable { .. } => {
                    out.to_enable.push(m.extension_id.clone());
                    ("enable", None, Some("shared".to_string()))
                }
            };
            out.antigravity_scope_changes
                .push(crate::services::preset::AntigravityScopeChange {
                    extension_id: m.extension_id.clone(),
                    kind: "mcp".into(),
                    action: action.into(),
                    current_scope,
                    target_scope,
                    affected_hosts: "app_and_cli".into(),
                });
        }
    }
    for d in &plan.disable_skills {
        out.to_disable.push(d.extension_id.clone());
        let affected_hosts = if d.scope == "shared" {
            "app_and_cli".to_string()
        } else {
            "cli_only".to_string()
        };
        out.antigravity_scope_changes
            .push(crate::services::preset::AntigravityScopeChange {
                extension_id: d.extension_id.clone(),
                kind: "skill".into(),
                action: "disable".into(),
                current_scope: Some(d.scope.clone()),
                target_scope: None,
                affected_hosts,
            });
    }
    let touches_mcp = !plan.mcp.is_empty()
        || has_active_mcp_base_conn(conn)?
        || !dao::get_preset_mcp_ownership_conn(conn, TOOL)
            .map_err(|e| e.to_string())?
            .is_empty();
    let has_manual_recovery = match dao::list_mcp_manual_recoveries_conn(conn) {
        Ok(list) => !list.is_empty(),
        Err(_) => true,
    };
    out.touches_mcp = touches_mcp;
    out.mcp_manual_recovery_blocked = touches_mcp && has_manual_recovery;
    Ok(out)
}

pub fn preview_antigravity_preset(
    preset_id: &str,
) -> Result<crate::services::preset::ApplyPreview, String> {
    let _guard = super::actions::lock_skill_mutations();
    let home = dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME".to_string())?;
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    preview_apply_engine(&home, &conn, preset_id)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StepDetail {
    before: Option<dao::DeploymentRecord>,
    backup: Option<String>,
    after: Option<dao::DeploymentRecord>,
    name: Option<String>,
    mcp_original_backup: Option<String>,
    mcp_original_existed: Option<bool>,
    mcp_original_sha: Option<String>,
    mcp_after_sha: Option<String>,
    mcp_after_existed: Option<bool>,
    skill_scope: Option<String>,
    skill_target: Option<String>,
    skill_digest: Option<String>,
    skill_revision: Option<i64>,
    skill_expects_absent: Option<bool>,
    run_dir: Option<String>,
    mcp_base_created: Option<bool>,
    mcp_base_backup: Option<String>,
    rollback_stage: Option<String>,
    target_missing_before: Option<bool>,
}

#[derive(Debug, Clone)]
enum AppliedKind {
    Skill,
    Mcp,
}

#[derive(Debug, Clone)]
struct AppliedStep {
    progress_id: i64,
    ext_id: String,
    kind: AppliedKind,
    detail: StepDetail,
}

fn log_step(
    conn: &Connection,
    preset_id: &str,
    order: i64,
    action: &str,
    ext_id: &str,
    detail: &StepDetail,
) -> Result<i64, String> {
    let json = serde_json::to_string(detail).map_err(|e| e.to_string())?;
    dao::add_preset_progress_conn(
        conn, preset_id, TOOL, order, action, ext_id, "prepared", &json,
    )
    .map_err(|e| e.to_string())
}

fn set_step_phase(
    conn: &Connection,
    id: i64,
    phase: &str,
    detail: &StepDetail,
) -> Result<(), String> {
    let json = serde_json::to_string(detail).map_err(|e| e.to_string())?;
    dao::set_preset_progress_phase_conn(conn, id, phase, Some(&json)).map_err(|e| e.to_string())
}

#[cfg(test)]
thread_local! {
    static CAPTURE_AFTER_COPY_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(&Path)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_capture_after_copy_hook(dest: &Path) {
    CAPTURE_AFTER_COPY_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().as_mut() {
            f(dest);
        }
    });
}

fn cleanup_capture_base_failed(
    home: &Path,
    verified: &[(PathBuf, String)],
    base_dir: &Path,
    errors: &mut Vec<String>,
) {
    let root = deploy::work_root(home).join("preset-base");
    for (path, digest) in verified {
        let _ = cleanup_recorded_path(home, path, Some(digest), &root, errors);
    }
    match std::fs::remove_dir(base_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
            errors.push(format!(
                "{}: untracked content preserved",
                base_dir.display()
            ));
        }
        Err(e) => errors.push(format!("{}: {e}", base_dir.display())),
    }
    let _ = std::fs::remove_dir(&root);
}

fn capture_base_snapshot(
    home: &Path,
    conn: &Connection,
) -> Result<Vec<(PathBuf, Option<String>)>, String> {
    let current = dao::list_deployments_conn(conn).map_err(|e| e.to_string())?;
    let base_dir = deploy::work_root(home)
        .join("preset-base")
        .join(run_token("base"));
    let mut verified_files: Vec<(PathBuf, String)> = Vec::new();
    let mut base_records = Vec::new();
    let build_res: Result<(), String> = (|| {
        for rec in &current {
            let target = PathBuf::from(&rec.target_key);
            let source_dir = match target_digest(&target)? {
                Some(actual) => {
                    if actual != rec.deployed_digest {
                        return Err(format!(
                            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target changed during base capture; preserved",
                            rec.extension_id
                        ));
                    }
                    target
                }
                None => {
                    // 目标原本缺失但仓库仍保留原版本：从仓库制作并核对独立备份，避免后续覆盖丢失。
                    let name = rec.extension_id.strip_prefix("skill-").ok_or_else(|| {
                        format!(
                            "ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}",
                            rec.extension_id
                        )
                    })?;
                    let repo = repo_skill_path(home, name);
                    if package::digest_package(&repo).ok().as_deref()
                        != Some(rec.deployed_digest.as_str())
                    {
                        return Err(format!(
                            "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target missing and repo source unavailable during base capture; preserved",
                            rec.extension_id
                        ));
                    }
                    repo
                }
            };
            let dest = base_dir.join(super::fs_token("dep", &rec.extension_id));
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            if std::fs::symlink_metadata(&dest).is_ok() {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: base backup slot occupied; preserved",
                    rec.extension_id
                ));
            }
            package::copy_package(&source_dir, &dest)?;
            if package::digest_package(&dest).ok().as_deref() != Some(rec.deployed_digest.as_str())
            {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: base backup digest mismatch; preserved",
                    rec.extension_id
                ));
            }
            verified_files.push((dest.clone(), rec.deployed_digest.clone()));
            #[cfg(test)]
            run_capture_after_copy_hook(&dest);
            base_records.push(dao::BaseDeploymentRecord {
                extension_id: rec.extension_id.clone(),
                scope: rec.scope.clone(),
                target_key: rec.target_key.clone(),
                source_digest: rec.source_digest.clone(),
                deployed_digest: rec.deployed_digest.clone(),
                revision: rec.revision,
                backup_path: Some(dest.to_string_lossy().to_string()),
            });
        }
        Ok(())
    })();
    let cleanup_with_errors = |err: String, verified: &[(PathBuf, String)]| -> String {
        let mut cleanup_errors = Vec::new();
        cleanup_capture_base_failed(home, verified, &base_dir, &mut cleanup_errors);
        if cleanup_errors.is_empty() {
            err
        } else {
            format!(
                "{err}; ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}",
                cleanup_errors.join("; ")
            )
        }
    };
    if let Err(e) = build_res {
        return Err(cleanup_with_errors(e, &verified_files));
    }
    let save_res: Result<(), String> = (|| {
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("DB_SNAPSHOT_SAVE_FAIL: snapshot save failed: {e}"))?;
        tx.execute(
            "DELETE FROM tool_base_snapshot_items WHERE tool_id = ?1",
            [TOOL],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT OR REPLACE INTO tool_base_snapshots (tool_id, active_preset_id, created_at) VALUES (?1, NULL, ?2)",
            rusqlite::params![TOOL, chrono::Utc::now().to_rfc3339()],
        )
        .map_err(|e| e.to_string())?;
        for rec in &base_records {
            tx.execute(
                "INSERT INTO tool_base_snapshot_items (tool_id, extension_id, kind, origin) VALUES (?1, ?2, 'skill', 'mam')",
                rusqlite::params![TOOL, rec.extension_id],
            )
            .map_err(|e| e.to_string())?;
        }
        dao::replace_base_deployments_tx(&tx, &base_records).map_err(|e| e.to_string())?;
        tx.commit()
            .map_err(|e| format!("DB_SNAPSHOT_SAVE_FAIL: snapshot save failed: {e}"))
    })();
    if let Err(e) = save_res {
        return Err(cleanup_with_errors(e, &verified_files));
    }
    let entries = verified_files
        .into_iter()
        .map(|(p, digest)| (p, Some(digest)))
        .collect();
    Ok(entries)
}

struct PreparedBaseMcp {
    backup_path: Option<PathBuf>,
    record: dao::BaseMcpRecord,
}

/// 准备独立 MCP 基底备份（不写账本）：校验预检 revision，备份摘要必须与预检一致；
/// 调用方在同一事务内保存 base_mcp 记录并标记批次头，失败清理可识别新增归属。
fn prepare_base_mcp_if_needed(
    home: &Path,
    conn: &Connection,
    plan: &PresetPlan,
    mcp_path: &Path,
    mcp_revision: Option<&ag_mcp::McpFileRevision>,
) -> Result<Option<PreparedBaseMcp>, String> {
    if plan.mcp.is_empty() {
        return Ok(None);
    }
    if dao::get_base_mcp_conn(conn, TOOL)
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Ok(None);
    }
    let initial = mcp_revision.ok_or_else(|| {
        "ANTIGRAVITY_MCP_READ_FAIL: missing precheck revision for base capture".to_string()
    })?;
    let current = ag_mcp::read_revision_result(mcp_path)?;
    if current.exists != initial.exists || current.sha256 != initial.sha256 {
        return Err(
            "ANTIGRAVITY_MCP_STALE_REVISION: MCP changed before base capture; preserving".into(),
        );
    }
    let backup = deploy::work_root(home)
        .join("preset-base")
        .join(run_token("mcp-original"));
    match std::fs::symlink_metadata(&backup) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(
                "ANTIGRAVITY_MCP_STALE_REVISION: base MCP backup slot occupied; preserved".into(),
            )
        }
        Err(e) => {
            return Err(format!(
                "ANTIGRAVITY_MCP_STALE_REVISION: base MCP backup slot check failed: {e}; preserved"
            ))
        }
    }
    #[cfg(test)]
    run_before_base_mcp_backup_hook(&backup);
    let sha =
        ag_mcp::snapshot_to_backup_checked(mcp_path, &backup, initial.exists, &initial.sha256)?;
    let existed = sha.is_some();
    let original_sha = sha.clone().unwrap_or_default();
    let rec = dao::BaseMcpRecord {
        tool_id: TOOL.to_string(),
        backup_path: existed.then(|| backup.to_string_lossy().to_string()),
        original_sha: original_sha.clone(),
        applied_sha: original_sha,
        original_existed: existed,
    };
    Ok(Some(PreparedBaseMcp {
        backup_path: existed.then_some(backup),
        record: rec,
    }))
}

/// 恢复某一步的 Skill 前置状态（用于失败逆序回滚或基底恢复）。
#[cfg(test)]
fn restore_skill_prestate(
    home: &Path,
    conn: &Connection,
    ext_id: &str,
    before: &dao::DeploymentRecord,
    backup: Option<&Path>,
) -> Result<(), String> {
    let name = ext_id
        .strip_prefix("skill-")
        .ok_or_else(|| format!("ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {ext_id}"))?;
    let scope = scope_from_str(&before.scope).ok_or_else(|| {
        format!(
            "ANTIGRAVITY_BAD_DEPLOY_SCOPE: bad deploy scope: {}",
            before.scope
        )
    })?;
    let current = dao::get_deployment_conn(conn, ext_id).map_err(|e| e.to_string())?;
    if let Some(cur) = &current {
        let cur_target_ok = target_digest(Path::new(&cur.target_key))?.as_deref()
            == Some(cur.deployed_digest.as_str());
        if cur.scope == before.scope
            && cur.target_key == before.target_key
            && cur.deployed_digest == before.deployed_digest
            && cur_target_ok
        {
            return Ok(());
        }
    }
    // 先验证回滚来源，再动当前部署：来源不可用/摘要不符时零撤销、保留现场。
    let source = match backup {
        Some(b) if b.exists() && deploy::managed_work_path(home, b) => {
            let d = package::digest_package(b)?;
            if d != before.deployed_digest {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: rollback backup digest mismatch; preserving"
                        .into(),
                );
            }
            b.to_path_buf()
        }
        _ => {
            let repo = repo_skill_path(home, name);
            let repo_ok = package::digest_package(&repo).ok().as_deref()
                == Some(before.deployed_digest.as_str());
            if !repo_ok {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: rollback source missing or version mismatch; preserving"
                        .into(),
                );
            }
            repo
        }
    };
    if let Some(cur) = current {
        let already_before = cur.scope == before.scope
            && cur.target_key == before.target_key
            && cur.deployed_digest == before.deployed_digest;
        let cur_target = PathBuf::from(&cur.target_key);
        match target_digest(&cur_target)? {
            Some(d) if d == cur.deployed_digest => {
                deploy::undeploy_skill(home, conn, ext_id).map_err(|e| e.to_string())?;
            }
            None => {
                deploy::undeploy_skill(home, conn, ext_id).map_err(|e| e.to_string())?;
            }
            _ if !already_before => {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: skill rollback found external modification; preserved"
                        .into(),
                )
            }
            _ => {}
        }
    }
    deploy::deploy_skill_engine(home, conn, ext_id, name, scope, &source)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn deployment_matches(
    rec: &dao::DeploymentRecord,
    scope: &str,
    target: &str,
    digest: &str,
    revision: Option<i64>,
) -> bool {
    rec.scope == scope
        && rec.target_key == target
        && rec.deployed_digest == digest
        && revision.is_none_or(|rev| rec.revision == rev)
}

fn persist_step_detail(conn: &Connection, id: i64, detail: &StepDetail) -> Result<(), String> {
    let json = serde_json::to_string(detail).map_err(|e| e.to_string())?;
    let n = dao::update_preset_progress_detail_conn(conn, id, &json).map_err(|e| e.to_string())?;
    if n != 1 {
        return Err(format!("progress detail update affected {n} rows"));
    }
    Ok(())
}

fn persist_rollback_stage(
    conn: &Connection,
    step: &AppliedStep,
    detail: &mut StepDetail,
    stage: &str,
) -> Result<(), String> {
    if detail.rollback_stage.as_deref() == Some(stage) {
        return Ok(());
    }
    let previous = detail.rollback_stage.clone();
    detail.rollback_stage = Some(stage.to_string());
    if let Err(e) = persist_step_detail(conn, step.progress_id, detail) {
        detail.rollback_stage = previous;
        return Err(format!("rollback stage persist failed: {e}; preserved"));
    }
    Ok(())
}

fn resolve_prestate_source(
    home: &Path,
    before: &dao::DeploymentRecord,
    backup: Option<&Path>,
) -> Result<PathBuf, String> {
    let name = before.extension_id.strip_prefix("skill-").ok_or_else(|| {
        format!(
            "ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}",
            before.extension_id
        )
    })?;
    match backup {
        Some(b) if b.exists() && deploy::managed_work_path(home, b) => {
            let d = package::digest_package(b)?;
            if d != before.deployed_digest {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: rollback backup digest mismatch; preserving"
                        .into(),
                );
            }
            Ok(b.to_path_buf())
        }
        _ => {
            let repo = repo_skill_path(home, name);
            if package::digest_package(&repo).ok().as_deref()
                != Some(before.deployed_digest.as_str())
            {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: rollback source missing or version mismatch; preserving"
                        .into(),
                );
            }
            Ok(repo)
        }
    }
}

fn owned_after_or_expected(step: &AppliedStep, cur: &dao::DeploymentRecord) -> bool {
    let after_match = step.detail.after.as_ref().is_some_and(|a| {
        deployment_matches(
            cur,
            &a.scope,
            &a.target_key,
            &a.deployed_digest,
            Some(a.revision),
        )
    });
    let expected_match = match (
        step.detail.skill_scope.as_deref(),
        step.detail.skill_target.as_deref(),
        step.detail.skill_digest.as_deref(),
    ) {
        (Some(scope), Some(target), Some(digest)) => {
            deployment_matches(cur, scope, target, digest, step.detail.skill_revision)
        }
        _ => false,
    };
    after_match || expected_match
}

fn rollback_skill_step(
    home: &Path,
    conn: &Connection,
    step: &AppliedStep,
    detail: &mut StepDetail,
) -> Result<(), String> {
    let stage = detail.rollback_stage.as_deref();
    let rollback_in_progress = matches!(
        stage,
        Some("removing_current" | "restoring_previous" | "previous_restored")
    );
    let current = dao::get_deployment_conn(conn, &step.ext_id).map_err(|e| e.to_string())?;
    let scope = scope_from_str(
        &detail
            .before
            .as_ref()
            .map(|b| b.scope.clone())
            .or_else(|| detail.skill_scope.clone())
            .unwrap_or_default(),
    );
    if detail.before.is_none() {
        // 原本无部署：撤销本步骤新增的部署。
        return (|| -> Result<(), String> {
            let target_path = detail
                .skill_target
                .clone()
                .or_else(|| current.as_ref().map(|c| c.target_key.clone()))
                .ok_or_else(|| {
                    "ANTIGRAVITY_DEPLOY_CONFLICT: missing rollback target".to_string()
                })?;
            let target_d = target_digest(Path::new(&target_path))?;
            match current {
                None => {
                    if target_d.is_some() {
                        return Err(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: target exists without deployment record; preserved"
                            .into(),
                    );
                    }
                    Ok(())
                }
                Some(cur) => {
                    if let Some(actual) = &target_d {
                        if actual != &cur.deployed_digest {
                            return Err(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: target externally modified; preserving"
                                .into(),
                        );
                        }
                    }
                    if !owned_after_or_expected(step, &cur) {
                        return Err(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: new deployment not owned by unfinished step; preserved"
                            .into(),
                    );
                    }
                    persist_rollback_stage(conn, step, detail, "removing_current")?;
                    deploy::undeploy_skill(home, conn, &step.ext_id)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                }
            }
        })();
    }
    let before = detail.before.clone().expect("checked before");
    {
        let target_d = target_digest(Path::new(&before.target_key))?;
        if detail.target_missing_before == Some(true) {
            // 原前态为“部署账本存在但目标缺失”：若账本仍是精确前态且目标仍缺失，说明尚未产生副作用。
            let exact_before_ledger = current.as_ref().is_some_and(|c| {
                c.scope == before.scope
                    && c.target_key == before.target_key
                    && c.deployed_digest == before.deployed_digest
                    && c.revision == before.revision
            });
            let exact_before_missing = exact_before_ledger && target_d.is_none();
            if exact_before_missing {
                return Ok(());
            }
            if exact_before_ledger && target_d.is_some() {
                return Err(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: target reappeared while original deployment was missing; external content preserved",
                    step.ext_id
                ));
            }
            // 已产生新部署副作用：撤销后恢复原账本/分配，保持目标缺失。
            if let Some(cur) = current {
                if let Some(actual) = &target_d {
                    if actual != &cur.deployed_digest {
                        return Err(
                            "ANTIGRAVITY_DEPLOY_CONFLICT: target externally modified before missing-target rollback; preserved"
                                .into(),
                        );
                    }
                }
                if !owned_after_or_expected(step, &cur) && !rollback_in_progress {
                    return Err(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: current deployment not owned by unfinished step; preserved"
                            .into(),
                    );
                }
                persist_rollback_stage(conn, step, detail, "removing_current")?;
                deploy::undeploy_skill(home, conn, &step.ext_id).map_err(|e| e.to_string())?;
            } else if target_d.is_some() {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: target exists without deployment during missing-target rollback; preserved"
                        .into(),
                );
            }
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| format!("rollback ledger restore tx failed: {e}"))?;
            dao::upsert_deployment_tx(&tx, &before).map_err(|e| e.to_string())?;
            let now = chrono::Utc::now().to_rfc3339();
            let asg_id = format!("{}-antigravity", before.extension_id);
            tx.execute(
                "INSERT OR REPLACE INTO extension_assignments
                 (id, extension_id, agent_tool_id, sub_agent_id, enabled, link_status, assigned_at)
                 VALUES (?1, ?2, 'antigravity', NULL, 1, 'managed', ?3)",
                rusqlite::params![asg_id, before.extension_id, now],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            if target_digest(Path::new(&before.target_key))?.is_some() {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: target became present during missing-target rollback; preserved"
                        .into(),
                );
            }
            return Ok(());
        }
        let same_before = current.as_ref().is_some_and(|c| {
            c.scope == before.scope
                && c.target_key == before.target_key
                && c.deployed_digest == before.deployed_digest
        });
        let before_record_exact = current.as_ref().is_some_and(|c| {
            c.scope == before.scope
                && c.target_key == before.target_key
                && c.deployed_digest == before.deployed_digest
                && c.revision == before.revision
        });
        if same_before
            && target_d.as_deref() == Some(before.deployed_digest.as_str())
            && (rollback_in_progress
                || current
                    .as_ref()
                    .is_some_and(|c| c.revision == before.revision))
        {
            return Ok(());
        }
        if before_record_exact && target_d.is_none() && detail.target_missing_before == Some(true) {
            // 执行前目标本就缺失且账本仍为原记录：步骤尚未产生副作用，按原状态完成回滚。
            return Ok(());
        }
        let source =
            resolve_prestate_source(home, &before, detail.backup.as_deref().map(Path::new))?;
        if let Some(cur) = current {
            if let Some(actual) = &target_d {
                if actual != &cur.deployed_digest {
                    return Err(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: skill rollback found external modification; preserved"
                            .into(),
                    );
                }
            }
            let cur_is_before = cur.scope == before.scope
                && cur.target_key == before.target_key
                && cur.deployed_digest == before.deployed_digest;
            let owned = if detail.skill_expects_absent == Some(true) {
                // 停用步骤的 skill_* 字段描述原部署，不得作为新部署归属证据。
                detail.after.as_ref().is_some_and(|a| {
                    deployment_matches(
                        &cur,
                        &a.scope,
                        &a.target_key,
                        &a.deployed_digest,
                        Some(a.revision),
                    )
                })
            } else {
                owned_after_or_expected(step, &cur)
            };
            if !(owned || (rollback_in_progress && cur_is_before)) {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: current deployment not owned by unfinished step; preserved"
                        .into(),
                );
            }
            persist_rollback_stage(conn, step, detail, "removing_current")?;
            deploy::undeploy_skill(home, conn, &step.ext_id).map_err(|e| e.to_string())?;
        } else if target_d.is_some() {
            return Err(
                "ANTIGRAVITY_DEPLOY_CONFLICT: target exists without deployment record during rollback; preserved"
                    .into(),
            );
        } else {
            persist_rollback_stage(conn, step, detail, "removing_current")?;
        }
        persist_rollback_stage(conn, step, detail, "restoring_previous")?;
        let scope = scope.ok_or_else(|| {
            format!(
                "ANTIGRAVITY_BAD_DEPLOY_SCOPE: bad deploy scope: {}",
                before.scope
            )
        })?;
        let name = step
            .ext_id
            .strip_prefix("skill-")
            .ok_or_else(|| format!("ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}", step.ext_id))?;
        deploy::deploy_skill_engine_expected(
            home,
            conn,
            &step.ext_id,
            name,
            scope,
            &source,
            &before.deployed_digest,
        )
        .map_err(|e| e.to_string())?;
        let restored = dao::get_deployment_conn(conn, &step.ext_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                "ANTIGRAVITY_DEPLOY_CONFLICT: restored deployment record missing".to_string()
            })?;
        let restored_target = target_digest(Path::new(&restored.target_key))?;
        if restored.scope != before.scope
            || restored.target_key != before.target_key
            || restored.deployed_digest != before.deployed_digest
            || restored_target.as_deref() != Some(before.deployed_digest.as_str())
        {
            return Err(
                "ANTIGRAVITY_DEPLOY_CONFLICT: restored deployment does not match prestate; preserved"
                    .into(),
            );
        }
        Ok(())
    }
}

fn mcp_after_matches(detail: &StepDetail, current: &Option<Vec<u8>>) -> bool {
    let existed = detail.mcp_after_existed.unwrap_or(true);
    if !existed {
        return current.is_none();
    }
    match (detail.mcp_after_sha.as_deref(), current) {
        (Some(sha), Some(bytes)) => ag_mcp::sha256_hex(bytes) == sha,
        _ => false,
    }
}

fn mcp_original_matches(detail: &StepDetail, current: &Option<Vec<u8>>) -> bool {
    let existed = detail.mcp_original_existed.unwrap_or(false);
    if !existed {
        return current.is_none();
    }
    match (detail.mcp_original_sha.as_deref(), current) {
        (Some(sha), Some(bytes)) if !sha.is_empty() => ag_mcp::sha256_hex(bytes) == sha,
        _ => false,
    }
}

fn mark_rollback_phase(
    conn: &Connection,
    clean: &mut bool,
    conflicts: &mut Vec<String>,
    step: &AppliedStep,
    phase: &str,
) {
    if let Err(e) = set_step_phase(conn, step.progress_id, phase, &step.detail) {
        *clean = false;
        conflicts.push(format!(
            "{}: progress phase update failed: {e}",
            step.ext_id
        ));
    }
}

fn rollback_applied(
    home: &Path,
    conn: &Connection,
    applied: &[AppliedStep],
    conflicts: &mut Vec<String>,
) -> bool {
    rollback_applied_with_mode(home, conn, applied, conflicts, false)
}

fn rollback_applied_with_mode(
    home: &Path,
    conn: &Connection,
    applied: &[AppliedStep],
    conflicts: &mut Vec<String>,
    skip_mcp: bool,
) -> bool {
    let mut clean = true;
    let mcp_steps: Vec<&AppliedStep> = applied
        .iter()
        .filter(|s| matches!(s.kind, AppliedKind::Mcp))
        .collect();
    if skip_mcp && !mcp_steps.is_empty() {
        clean = false;
        conflicts.push(
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: MCP manual recovery conflict occurred; skipping automatic MCP rollback"
                .into(),
        );
    } else if let Some(last_mcp) = mcp_steps.last() {
        let detail = &last_mcp.detail;
        let backup = detail.mcp_original_backup.clone().map(PathBuf::from);
        let existed = detail.mcp_original_existed.unwrap_or(false);
        let mcp_path = ag_mcp::config_path(home);
        let mut validation_error: Option<String> = None;
        if existed {
            let expected_original = detail.mcp_original_sha.as_deref().unwrap_or("");
            match backup.as_deref() {
                Some(bp) if deploy::managed_work_path(home, bp) && bp.is_file() => {
                    match std::fs::read(bp) {
                        Ok(bytes)
                            if !expected_original.is_empty()
                                && ag_mcp::sha256_hex(&bytes) == expected_original => {}
                        _ => {
                            validation_error = Some(
                                "ANTIGRAVITY_DEPLOY_CONFLICT: MCP rollback backup missing or digest mismatch; preserving"
                                    .into(),
                            )
                        }
                    }
                }
                _ => {
                    validation_error = Some(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: MCP rollback backup unavailable; preserving"
                            .into(),
                    )
                }
            }
        } else if backup.is_some() {
            validation_error = Some(
                "ANTIGRAVITY_DEPLOY_CONFLICT: unexpected MCP backup for originally absent config; preserving"
                    .into(),
            );
        }
        let mut current_read_error = false;
        let current_bytes = match ag_mcp::read_config_bytes_strict(&mcp_path) {
            Ok(v) => v,
            Err(e) => {
                current_read_error = true;
                validation_error.get_or_insert_with(|| e);
                None
            }
        };
        let original_state = !current_read_error && mcp_original_matches(detail, &current_bytes);
        let res = if original_state {
            Ok(())
        } else if let Some(err) = validation_error {
            Err(err)
        } else {
            let owned_current = mcp_steps
                .iter()
                .any(|s| mcp_after_matches(&s.detail, &current_bytes));
            if !owned_current {
                Err(
                    "ANTIGRAVITY_MCP_STALE_REVISION: current MCP content not owned by unfinished run; preserved"
                        .into(),
                )
            } else {
                let mcp_norm = mcp_path.to_string_lossy().replace('\\', "/");
                let existing_lock = dao::list_mcp_manual_recoveries_conn(conn)
                    .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: read mcp manual recoveries failed: {e}"))
                    .map(|list| list.into_iter().any(|r| r.target.replace('\\', "/") == mcp_norm));
                match existing_lock {
                    Err(e) => Err(e),
                    Ok(true) => Err(
                        "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: MCP manual recovery lock active; skipping rollback write"
                            .into(),
                    ),
                    Ok(false) => {
                        let expected_current = current_bytes.as_ref().map(|b| ag_mcp::sha256_hex(b));
                        let expected_original = existed
                            .then(|| detail.mcp_original_sha.as_deref().unwrap_or(""))
                            .filter(|s| !s.is_empty());
                        ag_mcp::restore_from_snapshot_if_current(
                            &mcp_path,
                            expected_current.as_deref(),
                            backup.as_deref(),
                            expected_original,
                        )
                    }
                }
            }
        };
        if let Err(ref e) = res {
            if e.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
                match dao::record_manual_recovery_from_error_conn(conn, e, None) {
                    Ok(n) if n > 0 => {}
                    Ok(_) => conflicts
                        .push("ANTIGRAVITY_DATABASE_READ_FAIL: 未解析到人工恢复记录".to_string()),
                    Err(db_err) => conflicts.push(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 持久化人工恢复记录失败: {db_err}"
                    )),
                }
            }
        }
        for step in mcp_steps.iter().rev() {
            match &res {
                Ok(()) => mark_rollback_phase(conn, &mut clean, conflicts, step, "rolled_back"),
                Err(e) => {
                    clean = false;
                    mark_rollback_phase(conn, &mut clean, conflicts, step, "rollback_failed");
                    conflicts.push(format!("{}: {e}", step.ext_id));
                }
            }
        }
    }
    let mut failed_exts: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for step in applied.iter().rev() {
        if !matches!(step.kind, AppliedKind::Skill) {
            continue;
        }
        if failed_exts.contains(&step.ext_id) {
            // 同一技能较晚步骤回滚失败时，停止处理更早步骤，保留其原进度供下次逆序续办。
            continue;
        }
        let mut detail = step.detail.clone();
        let res = rollback_skill_step(home, conn, step, &mut detail);
        match res {
            Ok(()) => {
                if let Err(e) = set_step_phase(conn, step.progress_id, "rolled_back", &detail) {
                    clean = false;
                    failed_exts.insert(step.ext_id.clone());
                    conflicts.push(format!(
                        "{}: progress phase update failed: {e}",
                        step.ext_id
                    ));
                }
            }
            Err(e) => {
                clean = false;
                failed_exts.insert(step.ext_id.clone());
                if let Err(pe) = set_step_phase(conn, step.progress_id, "rollback_failed", &detail)
                {
                    conflicts.push(format!(
                        "{}: progress phase update failed: {pe}",
                        step.ext_id
                    ));
                }
                conflicts.push(format!("{}: {e}", step.ext_id));
            }
        }
    }
    clean
}

fn delete_base_snapshot_tx(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute(
        "DELETE FROM tool_base_snapshot_items WHERE tool_id = ?1",
        [TOOL],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM tool_base_snapshots WHERE tool_id = ?1", [TOOL])
        .map_err(|e| e.to_string())?;
    dao::delete_base_deployments_tx(tx).map_err(|e| e.to_string())?;
    dao::delete_base_mcp_conn(tx, TOOL).map_err(|e| e.to_string())?;
    dao::delete_preset_mcp_ownership_conn(tx, TOOL).map_err(|e| e.to_string())?;
    Ok(())
}

/// 在同一 SQLite 事务内完成「销毁基底快照（如需）+ 更新批次头为 rolled_back」。
/// 任一失败则整体回滚，保留日志与现场供再次恢复。
fn finish_failed_preset_tx(
    conn: &Connection,
    preset_id: Option<&str>,
    header_ids: &[i64],
    destroy_base: bool,
    remove_created_mcp_base: bool,
) -> Result<(), String> {
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("ANTIGRAVITY_PRESET_COMMIT_FAIL: cleanup transaction failed: {e}"))?;
    // 在任何基底删除、批次头终态更新之前先确认没有未收尾业务步骤。
    if let Some(pid) = preset_id {
        let mut stmt = tx
            .prepare(
                "SELECT id, phase FROM antigravity_preset_progress
                 WHERE tool_id = ?1 AND preset_id = ?2",
            )
            .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: progress inspect failed: {e}"))?;
        let mut unfinished = 0usize;
        let mapped = stmt
            .query_map(rusqlite::params![TOOL, pid], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: progress inspect failed: {e}"))?;
        for row in mapped {
            let (id, phase) = row.map_err(|e| {
                format!("ANTIGRAVITY_PRESET_READ_FAIL: progress inspect failed: {e}")
            })?;
            if !header_ids.contains(&id)
                && matches!(phase.as_str(), "prepared" | "applied" | "rollback_failed")
            {
                unfinished += 1;
            }
        }
        if unfinished != 0 {
            return Err(format!(
                "ANTIGRAVITY_PRESET_COMMIT_FAIL: {unfinished} unfinished step(s) remain before cleanup; preserved"
            ));
        }
    }
    if destroy_base {
        delete_base_snapshot_tx(&tx)?;
    } else if remove_created_mcp_base {
        dao::delete_base_mcp_conn(&tx, TOOL).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string(&StepDetail::default())
        .map_err(|e| format!("ANTIGRAVITY_PRESET_COMMIT_FAIL: detail serialize failed: {e}"))?;
    for id in header_ids {
        let n = tx
            .execute(
                "UPDATE antigravity_preset_progress
                 SET phase = 'rolled_back', detail_json = ?2
                 WHERE id = ?1 AND phase IN ('prepared', 'applied', 'rollback_failed')",
                rusqlite::params![id, json],
            )
            .map_err(|e| {
                format!("ANTIGRAVITY_PRESET_COMMIT_FAIL: header phase update failed: {e}")
            })?;
        if n != 1 {
            return Err(format!(
                "ANTIGRAVITY_PRESET_COMMIT_FAIL: header phase update affected {n} rows; preserved"
            ));
        }
    }
    tx.commit()
        .map_err(|e| format!("ANTIGRAVITY_PRESET_COMMIT_FAIL: cleanup commit failed: {e}"))
}

fn action_is_mcp(action: &str) -> bool {
    action.starts_with("mcp_") || action == "restore_mcp"
}

/// 是否存在任意未收尾预设步骤（含批次头/MCP）；用于与工具启停批次统一互斥。
pub(crate) fn has_unfinished_preset_step(conn: &Connection) -> Result<bool, String> {
    let rows = dao::list_all_preset_progress_conn(conn, TOOL).map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .any(|r| matches!(r.phase.as_str(), "prepared" | "applied" | "rollback_failed")))
}

pub(crate) fn has_active_mcp_base_conn(conn: &Connection) -> Result<bool, String> {
    Ok(dao::get_base_mcp_conn(conn, TOOL)
        .map_err(|e| e.to_string())?
        .is_some())
}

pub(crate) fn unfinished_preset_has_skill(conn: &Connection) -> Result<bool, String> {
    let rows = dao::list_all_preset_progress_conn(conn, TOOL).map_err(|e| e.to_string())?;
    Ok(rows.iter().any(|r| {
        matches!(r.phase.as_str(), "prepared" | "applied" | "rollback_failed")
            && r.action != "run_start"
            && !action_is_mcp(&r.action)
    }))
}

/// 恢复未完成预设批次：依据持久化进度与真实文件/账本逆序回滚；未完成时不覆盖新执行。
pub(crate) fn recover_unfinished_preset_engine(
    home: &Path,
    conn: &Connection,
) -> Result<Vec<String>, String> {
    let rows = dao::list_all_preset_progress_conn(conn, TOOL).map_err(|e| e.to_string())?;
    let unfinished: Vec<dao::PresetProgressRecord> = rows
        .into_iter()
        .filter(|r| matches!(r.phase.as_str(), "prepared" | "applied" | "rollback_failed"))
        .collect();
    if unfinished.is_empty() {
        return Ok(Vec::new());
    }
    let groups: BTreeMap<String, Vec<dao::PresetProgressRecord>> =
        unfinished.into_iter().fold(BTreeMap::new(), |mut acc, r| {
            acc.entry(r.preset_id.clone()).or_default().push(r);
            acc
        });
    if groups.len() > 1 {
        return Err(
            "ANTIGRAVITY_DEPLOY_CONFLICT: multiple unfinished preset runs; preserving logs".into(),
        );
    }
    let (preset_id, mut rows) = groups.into_iter().next().expect("non-empty");
    rows.sort_by_key(|r| (r.step_order, r.id));
    let mut steps = Vec::new();
    let mut header_touches_mcp = false;
    for r in &rows {
        let detail: StepDetail = serde_json::from_str(&r.detail_json)
            .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: progress corrupt: {e}"))?;
        if r.action == "run_start" {
            if detail.mcp_base_created == Some(true) || detail.mcp_base_backup.is_some() {
                header_touches_mcp = true;
            }
            continue;
        }
        let kind = if action_is_mcp(&r.action) {
            AppliedKind::Mcp
        } else {
            AppliedKind::Skill
        };
        steps.push(AppliedStep {
            progress_id: r.id,
            ext_id: r.extension_id.clone(),
            kind,
            detail,
        });
    }
    let touches_mcp =
        header_touches_mcp || steps.iter().any(|s| matches!(s.kind, AppliedKind::Mcp));
    if touches_mcp {
        let recoveries = dao::list_mcp_manual_recoveries_conn(conn).map_err(|e| {
            format!("ANTIGRAVITY_DATABASE_READ_FAIL: read mcp manual recoveries failed: {e}")
        })?;
        let mcp_path_norm = ag_mcp::config_path(home)
            .to_string_lossy()
            .replace('\\', "/");
        if recoveries
            .iter()
            .any(|rec| rec.target.replace('\\', "/") == mcp_path_norm)
        {
            return Err(
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: unfinished preset batch touches MCP while manual recovery lock is active; preserving entire batch"
                    .into(),
            );
        }
    }
    let mut conflicts = Vec::new();
    let clean = rollback_applied(home, conn, &steps, &mut conflicts);
    if !clean || !conflicts.is_empty() {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: unfinished preset {preset_id} rollback incomplete: {}",
            conflicts.join("; ")
        ));
    }
    let header_ids: Vec<i64> = rows
        .iter()
        .filter(|r| r.action == "run_start")
        .map(|r| r.id)
        .collect();
    // 若基底快照无激活预设，它是本次未完成首次应用创建的；随事务一起销毁。
    let destroy_base = matches!(
        crate::database::dao::base_snapshot::try_get_base_snapshot_conn(conn, TOOL)
            .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: snapshot read failed: {e}"))?,
        Some((None, _))
    );
    let mut remove_created_mcp_base = false;
    let mut header_mcp_backups: Vec<PathBuf> = Vec::new();
    for r in rows.iter().filter(|r| r.action == "run_start") {
        if let Ok(detail) = serde_json::from_str::<StepDetail>(&r.detail_json) {
            if detail.mcp_base_created == Some(true) {
                remove_created_mcp_base = true;
            }
            if let Some(bp) = detail.mcp_base_backup {
                let p = PathBuf::from(bp);
                if deploy::managed_work_path(home, &p) {
                    header_mcp_backups.push(p);
                }
            }
        }
    }
    let base_entries: Vec<(PathBuf, Option<String>)> = if destroy_base {
        collect_base_entries_from_db(conn, home)?
    } else if remove_created_mcp_base {
        let all = collect_base_entries_from_db(conn, home)?;
        let mut kept: Vec<(PathBuf, Option<String>)> = all
            .into_iter()
            .filter(|(p, _)| header_mcp_backups.iter().any(|h| h == p))
            .collect();
        for h in &header_mcp_backups {
            if !kept.iter().any(|(p, _)| p == h) {
                kept.push((h.clone(), None));
            }
        }
        kept
    } else {
        Vec::new()
    };
    finish_failed_preset_tx(
        conn,
        Some(&preset_id),
        &header_ids,
        destroy_base,
        remove_created_mcp_base,
    )?;
    // 只在事务成功后按已记录批次路径/摘要清理，无关内容保留并报告残留。
    let mut details: Vec<StepDetail> = Vec::new();
    let mut run_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for r in &rows {
        if let Ok(detail) = serde_json::from_str::<StepDetail>(&r.detail_json) {
            if let Some(dir) = &detail.run_dir {
                let p = PathBuf::from(dir);
                let work = deploy::work_root(home);
                if deploy::managed_work_path(home, &p)
                    && matches!(
                        p.parent(),
                        Some(parent)
                            if parent == work.join("preset-runs")
                                || parent == work.join("restore-runs")
                    )
                {
                    run_dirs.insert(p);
                }
            }
            details.push(detail);
        }
    }
    let mut cleanup_errors = Vec::new();
    for dir in run_dirs {
        let allowed = collect_details_allowed(&details, &dir);
        cleanup_batch_run_dir(home, &dir, &allowed, &mut cleanup_errors);
    }
    cleanup_base_entries(home, &base_entries, &mut cleanup_errors, destroy_base);
    if !cleanup_errors.is_empty() {
        return Err(format!(
            "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: preset {preset_id} rolled back but cleanup failed: {}",
            cleanup_errors.join("; ")
        ));
    }
    Ok(vec![format!(
        "preset {preset_id}: unfinished run rolled back"
    )])
}

fn cleanup_failed_apply(
    home: &Path,
    conn: &Connection,
    header_id: i64,
    preset_id: &str,
    captured_base: bool,
    created_mcp_base: bool,
    base_backups: &[(PathBuf, Option<String>)],
    run_dir: &Path,
    allowed: &[(PathBuf, Option<String>)],
    result: &mut crate::services::preset::ApplyResult,
) -> bool {
    if let Err(e) = finish_failed_preset_tx(
        conn,
        Some(preset_id),
        &[header_id],
        captured_base,
        created_mcp_base,
    ) {
        result.conflicts.push(format!(
            "ANTIGRAVITY_PRESET_COMMIT_FAIL: rollback cleanup failed: {e}; preserved"
        ));
        return false;
    }
    // 事务成功后确认该批次不再有未收尾步骤，才允许删除备份与运行目录。
    let unfinished = dao::list_preset_progress_conn(conn, preset_id, TOOL)
        .map(|rows| {
            rows.iter()
                .filter(|r| matches!(r.phase.as_str(), "prepared" | "applied" | "rollback_failed"))
                .count()
        })
        .unwrap_or(usize::MAX);
    if unfinished != 0 {
        result.conflicts.push(format!(
            "ANTIGRAVITY_PRESET_COMMIT_FAIL: {unfinished} unfinished preset step(s) remain; cleanup preserved"
        ));
        return false;
    }
    let mut cleanup_errors = Vec::new();
    cleanup_base_entries(home, base_backups, &mut cleanup_errors, captured_base);
    cleanup_batch_run_dir(home, run_dir, allowed, &mut cleanup_errors);
    if !cleanup_errors.is_empty() {
        result.conflicts.push(format!(
            "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: residual files preserved/reported: {}",
            cleanup_errors.join("; ")
        ));
    }
    true
}

fn apply_preset_engine_inner(
    home: &Path,
    conn: &Connection,
    preset_id: &str,
    enforce_platform_gate: bool,
    expected_revision: Option<&str>,
    mcp_writer: &dyn Fn(
        &Path,
        &ag_mcp::McpFileRevision,
        &ag_mcp::McpOp,
    ) -> Result<ag_mcp::McpFileRevision, String>,
) -> Result<crate::services::preset::ApplyResult, String> {
    if !crate::database::dao::agent_tool::get_tool_enabled_checked_conn(conn, TOOL)? {
        return Err("W5_TOOL_DISABLED:antigravity".to_string());
    }
    ensure_no_toggle_job(conn)?;
    if expected_revision.is_some() && has_unfinished_preset_step(conn)? {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset steps require recovery before confirmed apply; no writes performed"
                .into(),
        );
    }
    if enforce_platform_gate && !super::skill_write_enabled() && unfinished_preset_has_skill(conn)?
    {
        return Err(
            "ANTIGRAVITY_SKILL_WRITE_DISABLED: unfinished skill steps require recovery but skill write is closed; zero writes"
                .into(),
        );
    }
    if let Some(expected) = expected_revision {
        let current = compute_apply_plan_revision(home, conn, preset_id)?;
        if current != expected {
            return Err(
                "ANTIGRAVITY_PREVIEW_STALE: preset preview changed before apply; zero writes"
                    .into(),
            );
        }
    }
    // 先消费任何未完成批次；失败时保留日志现场并阻止覆盖。
    let _ = recover_unfinished_preset_engine(home, conn)?;
    let (plan, initial_mcp_rev) = load_preset_plan(home, conn, preset_id)?;
    let touches_mcp = !plan.mcp.is_empty()
        || has_active_mcp_base_conn(conn)?
        || !dao::get_preset_mcp_ownership_conn(conn, TOOL)
            .map_err(|e| e.to_string())?
            .is_empty();
    if touches_mcp {
        let recoveries = dao::list_mcp_manual_recoveries_conn(conn)
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"))?;
        if !recoveries.is_empty() {
            return Err(
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: unresolved MCP manual recovery; check preserved files and re-read config before applying MCP preset"
                    .into(),
            );
        }
    }
    if let Some(expected) = expected_revision {
        let current = apply_plan_revision(home, conn, preset_id, &plan, initial_mcp_rev.as_ref())?;
        if current != expected {
            return Err(
                "ANTIGRAVITY_PREVIEW_STALE: preset preview changed during recovery; zero writes"
                    .into(),
            );
        }
    }
    if enforce_platform_gate {
        let affects_skills = !plan.skills.is_empty() || !plan.disable_skills.is_empty();
        if affects_skills && !super::skill_write_enabled() {
            return Err(
                "ANTIGRAVITY_SKILL_WRITE_DISABLED: platform skill write closed; zero writes".into(),
            );
        }
        if plan.mcp.iter().any(|m| m.op.is_some()) && !super::mcp_write_enabled() {
            return Err("ANTIGRAVITY_MCP_WRITE_DISABLED: mcp write closed; zero writes".into());
        }
    }

    dao::delete_preset_progress_conn(conn, preset_id, TOOL).map_err(|e| e.to_string())?;
    let had_base = crate::database::dao::base_snapshot::try_get_base_snapshot_conn(conn, TOOL)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: snapshot read failed: {e}"))?
        .is_some();
    let mcp_path = ag_mcp::config_path(home);
    let mut captured_base = false;
    let mut created_mcp_base = false;
    let mut base_backups: Vec<(PathBuf, Option<String>)> = Vec::new();
    let mut mcp_original_backup: Option<PathBuf> = None;
    let mut mcp_original_sha: Option<String> = None;
    let mut mcp_original_existed = false;
    let run_dir = deploy::work_root(home)
        .join("preset-runs")
        .join(run_token("run"));
    // 批次头先落库，再捕获基底/备份；所有后续失败都能由恢复入口发现并清理。
    let mut header_detail = StepDetail {
        run_dir: Some(run_dir.to_string_lossy().to_string()),
        ..Default::default()
    };
    let header_id = log_step(conn, preset_id, 0, "run_start", "__run__", &header_detail)?;
    let setup_res: Result<(), String> = (|| {
        if !had_base {
            base_backups = capture_base_snapshot(home, conn)?;
            captured_base = true;
        }
        // MCP 基底独立捕获：纯 Skill 基底已存在时，首次涉及 MCP 也必须补建原文件备份；
        // 记录与批次头标记同一事务提交，保证失败清理只移除本次新增项。
        if let Some(prepared) =
            prepare_base_mcp_if_needed(home, &conn, &plan, &mcp_path, initial_mcp_rev.as_ref())?
        {
            if let Some(bp) = &prepared.backup_path {
                base_backups.push((bp.clone(), Some(prepared.record.original_sha.clone())));
            }
            header_detail.mcp_base_created = Some(true);
            header_detail.mcp_base_backup = prepared
                .backup_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string());
            let tx = conn.unchecked_transaction().map_err(|e| {
                format!("ANTIGRAVITY_PRESET_COMMIT_FAIL: base capture tx failed: {e}")
            })?;
            dao::save_base_mcp_conn(&tx, &prepared.record).map_err(|e| e.to_string())?;
            let header_json = serde_json::to_string(&header_detail).map_err(|e| e.to_string())?;
            let updated = tx
                .execute(
                    "UPDATE antigravity_preset_progress SET detail_json = ?2 WHERE id = ?1",
                    rusqlite::params![header_id, header_json],
                )
                .map_err(|e| e.to_string())?;
            if updated != 1 {
                return Err(format!(
                    "ANTIGRAVITY_PRESET_COMMIT_FAIL: base capture header update affected {updated} rows"
                ));
            }
            tx.commit().map_err(|e| {
                format!("ANTIGRAVITY_PRESET_COMMIT_FAIL: base capture commit failed: {e}")
            })?;
            created_mcp_base = true;
        }
        if plan.mcp.iter().any(|m| m.op.is_some()) {
            let expected_rev = initial_mcp_rev.as_ref().ok_or_else(|| {
                "ANTIGRAVITY_MCP_READ_FAIL: missing precheck revision for run backup".to_string()
            })?;
            let backup = run_dir.join("mcp-original");
            if expected_rev.exists {
                header_detail.mcp_original_backup = Some(backup.to_string_lossy().to_string());
                header_detail.mcp_original_existed = Some(true);
                header_detail.mcp_original_sha = Some(expected_rev.sha256.clone());
                let header_json =
                    serde_json::to_string(&header_detail).map_err(|e| e.to_string())?;
                let updated = conn
                    .execute(
                        "UPDATE antigravity_preset_progress SET detail_json = ?2 WHERE id = ?1",
                        rusqlite::params![header_id, header_json],
                    )
                    .map_err(|e| e.to_string())?;
                if updated != 1 {
                    return Err(format!(
                        "ANTIGRAVITY_PRESET_COMMIT_FAIL: mcp backup header update affected {updated} rows"
                    ));
                }
            }
            #[cfg(test)]
            run_before_run_mcp_backup_hook(&mcp_path);
            let sha = ag_mcp::snapshot_to_backup_checked(
                &mcp_path,
                &backup,
                expected_rev.exists,
                &expected_rev.sha256,
            )?;
            if let Some(sha) = sha {
                mcp_original_backup = Some(backup);
                mcp_original_sha = Some(sha);
                mcp_original_existed = true;
            }
        }
        Ok(())
    })();
    if let Err(e) = setup_res {
        // 批次头与新建基底快照必须同事务处理；失败则保留日志与备份现场供恢复重试。
        if let Err(cleanup_err) = finish_failed_preset_tx(
            conn,
            Some(preset_id),
            &[header_id],
            captured_base,
            created_mcp_base,
        ) {
            return Err(format!(
                "{e}; ANTIGRAVITY_PRESET_COMMIT_FAIL: setup cleanup failed: {cleanup_err}; preserved"
            ));
        }
        let mut cleanup_errors = Vec::new();
        cleanup_base_entries(home, &base_backups, &mut cleanup_errors, captured_base);
        let mut setup_allowed = Vec::new();
        if let (Some(bp), Some(sha)) = (&mcp_original_backup, &mcp_original_sha) {
            setup_allowed.push((bp.clone(), Some(sha.clone())));
        }
        cleanup_batch_run_dir(home, &run_dir, &setup_allowed, &mut cleanup_errors);
        if cleanup_errors.is_empty() {
            return Err(e);
        }
        return Err(format!(
            "{e}; ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: {}",
            cleanup_errors.join("; ")
        ));
    }
    let mut result = crate::services::preset::ApplyResult::default();
    let mut applied: Vec<AppliedStep> = Vec::new();
    let mut order = 0i64;
    let mut failure: Option<String> = None;
    let mut mcp_rev = initial_mcp_rev.clone();

    // 1) 差集停用非预设技能（严格沿用计划中固定的缺失/存在前态）
    for rec in &plan.disable_skills {
        if failure.is_some() {
            break;
        }
        let planned_missing = match plan.disable_skill_missing.get(&rec.extension_id) {
            Some(v) => *v,
            None => {
                failure = Some(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: disable prestate missing from plan; preserving",
                    rec.extension_id
                ));
                break;
            }
        };
        order += 1;
        let name = rec.extension_id.strip_prefix("skill-").map(str::to_string);
        let (backup, before_missing) = if planned_missing {
            (None, true)
        } else {
            let prestate = match backup_target_before(
                home,
                &run_dir,
                &rec.extension_id,
                &PathBuf::from(&rec.target_key),
                &rec.deployed_digest,
            ) {
                Ok(b) => b,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            };
            if prestate.missing() {
                failure = Some(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: planned disable target disappeared after precheck; preserving",
                    rec.extension_id
                ));
                break;
            }
            (prestate.backup(), false)
        };
        let detail = StepDetail {
            before: Some(rec.clone()),
            backup,
            name,
            skill_scope: Some(rec.scope.clone()),
            skill_target: Some(rec.target_key.clone()),
            skill_digest: Some(rec.deployed_digest.clone()),
            skill_expects_absent: Some(true),
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            target_missing_before: Some(before_missing),
            ..Default::default()
        };
        let pid = match log_step(
            conn,
            preset_id,
            order,
            "disable",
            &rec.extension_id,
            &detail,
        ) {
            Ok(pid) => pid,
            Err(e) => {
                failure = Some(format!("{}: progress log failed: {e}", rec.extension_id));
                break;
            }
        };
        #[cfg(test)]
        run_preset_before_disable_undeploy_hook(&rec.extension_id);
        let undeploy_res = if before_missing {
            deploy::undeploy_skill_with_missing_prestate_detail(home, conn, &rec.extension_id)
        } else {
            deploy::undeploy_skill_require_present_detail(home, conn, &rec.extension_id)
        };
        match undeploy_res {
            Ok((maybe_warn, maybe_detail)) => {
                if let Some(w) = maybe_warn {
                    result.cleanup_warnings.push(w);
                }
                if let Some(d) = maybe_detail {
                    result.cleanup_warning_details.push(d);
                }
                applied.push(AppliedStep {
                    progress_id: pid,
                    ext_id: rec.extension_id.clone(),
                    kind: AppliedKind::Skill,
                    detail: detail.clone(),
                });
                result.disabled.push(rec.extension_id.clone());
                if let Err(e) = set_step_phase(conn, pid, "applied", &detail) {
                    failure = Some(format!(
                        "{}: progress update failed after disable: {e}",
                        rec.extension_id
                    ));
                    break;
                }
            }
            Err(e) => {
                applied.push(AppliedStep {
                    progress_id: pid,
                    ext_id: rec.extension_id.clone(),
                    kind: AppliedKind::Skill,
                    detail: detail.clone(),
                });
                failure = Some(format!("{}: {e}", rec.extension_id));
            }
        }
    }

    // 2) 应用/迁移预设技能
    for skill in &plan.skills {
        if failure.is_some() {
            break;
        }
        if skill.action == SkillAction::NoOp {
            result.success += 1;
            continue;
        }
        order += 1;
        let prestate = match &skill.current {
            Some(rec) => match backup_target_before(
                home,
                &run_dir,
                &skill.extension_id,
                &PathBuf::from(&rec.target_key),
                &rec.deployed_digest,
            ) {
                Ok(b) => b,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            },
            None => TargetPrestate::Missing,
        };
        let backup = if skill.current.is_some() {
            prestate.backup()
        } else {
            None
        };
        let missing_target = skill.current.is_some() && prestate.missing();
        let detail = StepDetail {
            before: skill.current.clone(),
            backup,
            name: Some(skill.name.clone()),
            skill_scope: Some(skill.scope.as_str().to_string()),
            skill_target: Some(
                skill
                    .scope
                    .dir(home)
                    .join(&skill.name)
                    .to_string_lossy()
                    .to_string(),
            ),
            skill_digest: Some(skill.source_digest.clone()),
            skill_revision: Some(skill.current.as_ref().map(|c| c.revision + 1).unwrap_or(1)),
            skill_expects_absent: Some(false),
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            target_missing_before: Some(missing_target),
            ..Default::default()
        };
        let action = if skill.action == SkillAction::Migrate {
            "migrate"
        } else {
            "deploy"
        };
        let pid = match log_step(conn, preset_id, order, action, &skill.extension_id, &detail) {
            Ok(pid) => pid,
            Err(e) => {
                failure = Some(format!("{}: progress log failed: {e}", skill.extension_id));
                break;
            }
        };
        let deploy_res = if skill.action == SkillAction::Migrate {
            deploy::migrate_skill_engine_expected_with_warning(
                home,
                conn,
                &skill.extension_id,
                &skill.name,
                skill.scope,
                &skill.source,
                &skill.source_digest,
            )
            .map(|o| (o.cleanup_warning, o.cleanup_warning_detail))
        } else if missing_target {
            deploy::redeploy_missing_engine_expected_with_warning(
                home,
                conn,
                &skill.extension_id,
                &skill.name,
                skill.scope,
                &skill.source,
                &skill.source_digest,
            )
            .map(|o| (o.cleanup_warning, o.cleanup_warning_detail))
        } else {
            deploy::deploy_skill_engine_expected_with_warning(
                home,
                conn,
                &skill.extension_id,
                &skill.name,
                skill.scope,
                &skill.source,
                &skill.source_digest,
            )
            .map(|o| (o.cleanup_warning, o.cleanup_warning_detail))
        };
        match deploy_res {
            Ok((maybe_warn, maybe_detail)) => {
                if let Some(w) = maybe_warn {
                    result.cleanup_warnings.push(w);
                }
                if let Some(detail) = maybe_detail {
                    result.cleanup_warning_details.push(detail);
                }
                let after = match dao::get_deployment_conn(conn, &skill.extension_id) {
                    Ok(v) => v,
                    Err(e) => {
                        applied.push(AppliedStep {
                            progress_id: pid,
                            ext_id: skill.extension_id.clone(),
                            kind: AppliedKind::Skill,
                            detail: detail.clone(),
                        });
                        failure = Some(format!(
                            "{}: deployment readback failed after apply: {e}",
                            skill.extension_id
                        ));
                        break;
                    }
                };
                let mut applied_detail = detail.clone();
                applied_detail.after = after;
                applied.push(AppliedStep {
                    progress_id: pid,
                    ext_id: skill.extension_id.clone(),
                    kind: AppliedKind::Skill,
                    detail: applied_detail.clone(),
                });
                result.success += 1;
                if let Err(e) = set_step_phase(conn, pid, "applied", &applied_detail) {
                    failure = Some(format!(
                        "{}: progress update failed after deploy: {e}",
                        skill.extension_id
                    ));
                    break;
                }
            }
            Err(e) => {
                applied.push(AppliedStep {
                    progress_id: pid,
                    ext_id: skill.extension_id.clone(),
                    kind: AppliedKind::Skill,
                    detail: detail.clone(),
                });
                failure = Some(format!("{}: {e}", skill.extension_id));
            }
        }
    }

    // 3) MCP 操作（与技能统一回滚面；写入前预计算字节摘要并持久化）
    let mut mcp_manual_recovery_hit = false;
    if failure.is_none() {
        for m in &plan.mcp {
            let Some(op) = &m.op else {
                if !m.exit {
                    result.success += 1;
                }
                continue;
            };
            order += 1;
            let rev = match mcp_rev.as_ref() {
                Some(r) => r.clone(),
                None => {
                    failure = Some(format!(
                        "{}: ANTIGRAVITY_MCP_READ_FAIL: missing revision",
                        m.extension_id
                    ));
                    break;
                }
            };
            let expected_rev = match ag_mcp::preview_write(&mcp_path, &rev, op) {
                Ok((_, r)) => r,
                Err(e) => {
                    failure = Some(format!("{}: {e}", m.extension_id));
                    break;
                }
            };
            let detail = StepDetail {
                name: Some(m.name.clone()),
                mcp_original_backup: mcp_original_backup
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string()),
                mcp_original_existed: Some(mcp_original_existed),
                mcp_original_sha: mcp_original_sha.clone(),
                mcp_after_sha: Some(expected_rev.sha256.clone()),
                mcp_after_existed: Some(true),
                run_dir: Some(run_dir.to_string_lossy().to_string()),
                ..Default::default()
            };
            let action = match op {
                ag_mcp::McpOp::Create { .. } => "mcp_create",
                ag_mcp::McpOp::Edit { .. } => "mcp_edit",
                ag_mcp::McpOp::Enable { .. } => "mcp_enable",
                ag_mcp::McpOp::Disable { .. } => "mcp_disable",
                ag_mcp::McpOp::Remove { .. } => "mcp_remove",
            };
            let pid = match log_step(conn, preset_id, order, action, &m.extension_id, &detail) {
                Ok(pid) => pid,
                Err(e) => {
                    failure = Some(format!("{}: progress log failed: {e}", m.extension_id));
                    break;
                }
            };
            match mcp_writer(&mcp_path, &rev, op) {
                Ok(new_rev) => {
                    let revision_ok = new_rev.exists && new_rev.sha256 == expected_rev.sha256;
                    if revision_ok {
                        mcp_rev = Some(new_rev);
                    }
                    applied.push(AppliedStep {
                        progress_id: pid,
                        ext_id: m.extension_id.clone(),
                        kind: AppliedKind::Mcp,
                        detail: detail.clone(),
                    });
                    if !revision_ok {
                        failure = Some(format!(
                            "{}: ANTIGRAVITY_MCP_READBACK: written revision mismatch",
                            m.extension_id
                        ));
                        break;
                    }
                    match op {
                        ag_mcp::McpOp::Remove { .. } => {
                            result.removed.push(m.extension_id.clone());
                        }
                        ag_mcp::McpOp::Disable { .. } => {
                            result.disabled.push(m.extension_id.clone());
                        }
                        ag_mcp::McpOp::Create { .. }
                        | ag_mcp::McpOp::Edit { .. }
                        | ag_mcp::McpOp::Enable { .. } => {
                            result.success += 1;
                        }
                    }
                    if let Err(e) = set_step_phase(conn, pid, "applied", &detail) {
                        failure = Some(format!(
                            "{}: progress update failed after MCP write: {e}",
                            m.extension_id
                        ));
                        break;
                    }
                }
                Err(e) => {
                    if e.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
                        mcp_manual_recovery_hit = true;
                        match dao::record_manual_recovery_from_error_conn(
                            conn,
                            &e,
                            expected_revision,
                        ) {
                            Ok(n) if n > 0 => {}
                            Ok(_) => result.conflicts.push(
                                "ANTIGRAVITY_DATABASE_READ_FAIL: 未解析到人工恢复记录".to_string(),
                            ),
                            Err(db_err) => result.conflicts.push(format!(
                                "ANTIGRAVITY_DATABASE_READ_FAIL: 持久化人工恢复记录失败: {db_err}"
                            )),
                        }
                    } else {
                        // 非人工恢复冲突时纳入回滚面，由 rollback 读回判定实际状态。
                        applied.push(AppliedStep {
                            progress_id: pid,
                            ext_id: m.extension_id.clone(),
                            kind: AppliedKind::Mcp,
                            detail: detail.clone(),
                        });
                    }
                    failure = Some(format!("{}: {e}", m.extension_id));
                    break;
                }
            }
        }
    }

    #[cfg(test)]
    if failure.is_none() {
        run_apply_before_commit_hook();
    }
    if failure.is_none() {
        if let Err(e) = verify_apply_skill_final_states(home, conn, &plan) {
            failure = Some(e);
        }
    }
    // I-NEW-4：提交前复核 MCP 当前状态仍等于本次预检/最后写入 revision（含全 NoOp 计划）。
    if failure.is_none() && !plan.mcp.is_empty() {
        let expected = mcp_rev.as_ref().or(initial_mcp_rev.as_ref());
        match (expected, ag_mcp::read_revision_result(&mcp_path)) {
            (Some(exp), Ok(cur)) if cur.exists == exp.exists && cur.sha256 == exp.sha256 => {}
            (_, Ok(_)) => {
                failure = Some(
                    "ANTIGRAVITY_MCP_STALE_REVISION: MCP changed before preset commit; preserving"
                        .into(),
                )
            }
            (_, Err(e)) => {
                failure = Some(format!("antigravity-mcp: commit precheck read failed: {e}"))
            }
        }
    }

    if let Some(err) = failure {
        result.failures.push(err);
        let clean = rollback_applied_with_mode(
            home,
            conn,
            &applied,
            &mut result.conflicts,
            mcp_manual_recovery_hit,
        );
        for d in &mut result.cleanup_warning_details {
            d.business_committed = false;
        }
        if clean {
            let mut allowed = collect_steps_allowed(&applied, &run_dir);
            if let (Some(bp), Some(sha)) = (&mcp_original_backup, &mcp_original_sha) {
                if !allowed.iter().any(|(p, _)| p == bp) {
                    allowed.push((bp.clone(), Some(sha.clone())));
                }
            }
            let _cleanup_ok = cleanup_failed_apply(
                home,
                conn,
                header_id,
                preset_id,
                captured_base,
                created_mcp_base,
                &base_backups,
                &run_dir,
                &allowed,
                &mut result,
            );
        }
        return Ok(result);
    }

    // 成功：激活/记录历史/更新 MCP 基底 applied 摘要/登记预设接管项/标记进度 committed 同一事务。
    let commit_res = (|| -> Result<(), String> {
        let base_mcp_now = dao::get_base_mcp_conn(conn, TOOL).map_err(|e| e.to_string())?;
        let owned_mcp = compute_preset_mcp_owned_names(home, &plan, base_mcp_now.as_ref())?;
        let tx = conn.unchecked_transaction().map_err(|e| {
            format!("ANTIGRAVITY_PRESET_COMMIT_FAIL: preset commit transaction failed: {e}")
        })?;
        tx.execute(
            "UPDATE tool_base_snapshots SET active_preset_id = ?2 WHERE tool_id = ?1",
            rusqlite::params![TOOL, preset_id],
        )
        .map_err(|e| e.to_string())?;
        let now = chrono::Utc::now().to_rfc3339();
        let app_id = format!("{preset_id}-{TOOL}");
        tx.execute(
            "INSERT OR REPLACE INTO preset_applications (id, preset_id, agent_tool_id, applied_at, active) VALUES (?1, ?2, ?3, ?4, 1)",
            rusqlite::params![app_id, preset_id, TOOL, now],
        )
        .map_err(|e| e.to_string())?;
        if !plan.mcp.is_empty() {
            let applied_sha = match &mcp_rev {
                Some(rev) => rev.sha256.clone(),
                None => {
                    let base = dao::get_base_mcp_conn(&tx, TOOL)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| {
                            "ANTIGRAVITY_DEPLOY_CONFLICT: MCP base record missing".to_string()
                        })?;
                    base.original_sha
                }
            };
            let updated = dao::update_base_mcp_applied_conn(&tx, TOOL, &applied_sha)
                .map_err(|e| e.to_string())?;
            if updated != 1 {
                return Err(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: MCP base record missing during update".into(),
                );
            }
        }
        dao::set_preset_mcp_ownership_conn(&tx, TOOL, &owned_mcp).map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE antigravity_preset_progress SET phase = 'committed'
             WHERE preset_id = ?1 AND tool_id = ?2
               AND (phase = 'applied' OR action = 'run_start')",
            rusqlite::params![preset_id, TOOL],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    })();
    if let Err(e) = commit_res {
        result.failures.push(e);
        let clean = rollback_applied(home, conn, &applied, &mut result.conflicts);
        for d in &mut result.cleanup_warning_details {
            d.business_committed = false;
        }
        if clean {
            let mut allowed = collect_steps_allowed(&applied, &run_dir);
            if let (Some(bp), Some(sha)) = (&mcp_original_backup, &mcp_original_sha) {
                if !allowed.iter().any(|(p, _)| p == bp) {
                    allowed.push((bp.clone(), Some(sha.clone())));
                }
            }
            let _cleanup_ok = cleanup_failed_apply(
                home,
                conn,
                header_id,
                preset_id,
                captured_base,
                created_mcp_base,
                &base_backups,
                &run_dir,
                &allowed,
                &mut result,
            );
        }
        return Ok(result);
    }
    let mut cleanup_errors = Vec::new();
    cleanup_batch_run_dir(
        home,
        &run_dir,
        &collect_steps_allowed(&applied, &run_dir),
        &mut cleanup_errors,
    );
    for e in cleanup_errors {
        let (residue_path, reason) = match e.split_once(": ") {
            Some((p, r)) => (p.to_string(), r.to_string()),
            None => (run_dir.to_string_lossy().to_string(), e.clone()),
        };
        result.cleanup_warning_details.push(deploy::CleanupWarning {
            extension_id: preset_id.to_string(),
            operation: "apply_preset".to_string(),
            residue_path,
            reason,
            business_committed: true,
        });
        result.cleanup_warnings.push(format!(
            "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: leftover files preserved: {e}"
        ));
    }
    Ok(result)
}

#[cfg(test)]
pub(crate) fn apply_preset_engine(
    home: &Path,
    conn: &Connection,
    preset_id: &str,
    enforce_platform_gate: bool,
) -> Result<crate::services::preset::ApplyResult, String> {
    apply_preset_engine_expected(home, conn, preset_id, enforce_platform_gate, None)
}

pub(crate) fn apply_preset_engine_expected(
    home: &Path,
    conn: &Connection,
    preset_id: &str,
    enforce_platform_gate: bool,
    expected_revision: Option<&str>,
) -> Result<crate::services::preset::ApplyResult, String> {
    let mut res = apply_preset_engine_inner(
        home,
        conn,
        preset_id,
        enforce_platform_gate,
        expected_revision,
        &|path, rev, op| ag_mcp::write_config(path, rev, op),
    );
    if let Err(ref e) = res {
        if e.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
            match dao::record_manual_recovery_from_error_conn(conn, e, expected_revision) {
                Ok(n) if n > 0 => {}
                Ok(_) => {
                    return Err(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 未解析到人工恢复记录; {e}"
                    ));
                }
                Err(db_err) => {
                    return Err(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 持久化人工恢复记录失败: {db_err}; {e}"
                    ));
                }
            }
        }
    } else if let Ok(ref mut out) = res {
        let mut persist_errs = Vec::new();
        for msg in out.failures.iter().chain(out.conflicts.iter()) {
            if msg.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
                match dao::record_manual_recovery_from_error_conn(conn, msg, expected_revision) {
                    Ok(n) if n > 0 => {}
                    Ok(_) => persist_errs
                        .push("ANTIGRAVITY_DATABASE_READ_FAIL: 未解析到人工恢复记录".to_string()),
                    Err(db_err) => persist_errs.push(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 持久化人工恢复记录失败: {db_err}"
                    )),
                }
            }
        }
        if !persist_errs.is_empty() {
            out.conflicts.extend(persist_errs);
        }
        if !out.cleanup_warning_details.is_empty() {
            let _ = dao::record_cleanup_warnings_conn(conn, &out.cleanup_warning_details);
        }
    }
    res
}

/// 生产入口：固定真实 home + 全局 DB + 平台写入开关；可绑定预览修订。
pub fn apply_antigravity_preset_with_revision(
    preset_id: &str,
    expected_revision: Option<&str>,
) -> Result<crate::services::preset::ApplyResult, String> {
    if expected_revision.is_none() {
        return Err(
            "ANTIGRAVITY_PREVIEW_REQUIRED: preview revision required before antigravity preset apply".into(),
        );
    }
    let _guard = super::actions::lock_skill_mutations();
    let home = dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME".to_string())?;
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    apply_preset_engine_expected(&home, &conn, preset_id, true, expected_revision)
}

pub fn apply_antigravity_preset(
    preset_id: &str,
) -> Result<crate::services::preset::ApplyResult, String> {
    apply_antigravity_preset_with_revision(preset_id, None)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePreviewItem {
    pub extension_id: String,
    pub action: String,
    pub current_scope: Option<String>,
    pub target_scope: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RestorePreview {
    pub items: Vec<RestorePreviewItem>,
    pub conflicts: Vec<String>,
    pub mcp_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_revision: Option<String>,
    #[serde(default)]
    pub touches_mcp: bool,
    #[serde(default)]
    pub mcp_manual_recovery_blocked: bool,
}

struct RestoreAnalysis {
    base: Vec<dao::BaseDeploymentRecord>,
    current: Vec<dao::DeploymentRecord>,
    base_mcp: Option<dao::BaseMcpRecord>,
    remove_ids: BTreeSet<String>,
    remove_missing: BTreeMap<String, bool>,
    deploy_base: Vec<dao::BaseDeploymentRecord>,
    conflicts: Vec<String>,
    mcp_needs_restore: bool,
    mcp_expected_current_sha: Option<String>,
    mcp_expected_current_existed: bool,
    preview_items: Vec<RestorePreviewItem>,
    mcp_action: Option<String>,
}

/// 恢复默认与只读恢复预览共享的差异/冲突分析。
fn analyze_restore(home: &Path, conn: &Connection) -> Result<RestoreAnalysis, String> {
    let base = dao::list_base_deployments_conn(conn).map_err(|e| e.to_string())?;
    let base_mcp = dao::get_base_mcp_conn(conn, TOOL).map_err(|e| e.to_string())?;
    let current = dao::list_deployments_conn(conn).map_err(|e| e.to_string())?;
    let base_by_id: BTreeMap<&str, &dao::BaseDeploymentRecord> =
        base.iter().map(|b| (b.extension_id.as_str(), b)).collect();
    let mut conflicts = Vec::new();
    let mut remove_ids: BTreeSet<String> = BTreeSet::new();
    let mut remove_missing: BTreeMap<String, bool> = BTreeMap::new();
    let mut preview_items: Vec<RestorePreviewItem> = Vec::new();

    for cur in &current {
        let base_hit = base_by_id.get(cur.extension_id.as_str());
        let exact_scope = base_hit.is_some_and(|b| {
            b.scope == cur.scope
                && b.target_key == cur.target_key
                && b.deployed_digest == cur.deployed_digest
        });
        let target = PathBuf::from(&cur.target_key);
        let actual = match target_digest(&target) {
            Ok(v) => v,
            Err(e) => {
                conflicts.push(format!("{}: {e}", cur.extension_id));
                continue;
            }
        };
        let healthy = actual.as_deref() == Some(cur.deployed_digest.as_str());
        if !(exact_scope && healthy) {
            if actual.is_some() && !healthy {
                conflicts.push(format!(
                    "{}: external modification preserved",
                    cur.extension_id
                ));
                continue;
            }
            if actual.is_none() {
                let name = cur.extension_id.strip_prefix("skill-").ok_or_else(|| {
                    format!(
                        "ANTIGRAVITY_INVALID_REPO_ID: bad repo id: {}",
                        cur.extension_id
                    )
                })?;
                if package::digest_package(&repo_skill_path(home, name))
                    .ok()
                    .as_deref()
                    != Some(cur.deployed_digest.as_str())
                {
                    conflicts.push(format!(
                        "{}: ANTIGRAVITY_DEPLOY_CONFLICT: current target missing and original version source unavailable; preserving",
                        cur.extension_id
                    ));
                    continue;
                }
            }
            remove_ids.insert(cur.extension_id.clone());
            remove_missing.insert(cur.extension_id.clone(), actual.is_none());
            preview_items.push(RestorePreviewItem {
                extension_id: cur.extension_id.clone(),
                action: if base_hit.is_some() {
                    "migrate"
                } else {
                    "disable"
                }
                .into(),
                current_scope: Some(cur.scope.clone()),
                target_scope: base_hit.map(|b| b.scope.clone()),
            });
        }
    }

    let mut deploy_base: Vec<dao::BaseDeploymentRecord> = Vec::new();
    for b in &base {
        let cur_hit = current.iter().find(|c| c.extension_id == b.extension_id);
        let exact_healthy = cur_hit.is_some_and(|c| {
            c.scope == b.scope
                && c.target_key == b.target_key
                && c.deployed_digest == b.deployed_digest
                && target_digest(&PathBuf::from(&c.target_key))
                    .ok()
                    .flatten()
                    .as_deref()
                    == Some(c.deployed_digest.as_str())
        });
        if exact_healthy {
            preview_items.push(RestorePreviewItem {
                extension_id: b.extension_id.clone(),
                action: "keep".into(),
                current_scope: Some(b.scope.clone()),
                target_scope: Some(b.scope.clone()),
            });
            continue;
        }
        let target = PathBuf::from(&b.target_key);
        match target_digest(&target) {
            Ok(None) => {}
            Ok(Some(_)) => {
                let removed_owns = current
                    .iter()
                    .any(|c| remove_ids.contains(&c.extension_id) && c.target_key == b.target_key);
                if !removed_owns {
                    conflicts.push(format!(
                        "{}: restore target occupied externally; preserving",
                        b.extension_id
                    ));
                    continue;
                }
            }
            Err(e) => {
                conflicts.push(format!("{}: {e}", b.extension_id));
                continue;
            }
        }
        // 恢复来源必须与基底原部署摘要严格一致：备份或仓库均可，但不得用更新后的不同版本替代。
        let backup_ok = b.backup_path.as_deref().map(Path::new).is_some_and(|p| {
            deploy::managed_work_path(home, p)
                && p.is_dir()
                && package::digest_package(p).ok().as_deref() == Some(b.deployed_digest.as_str())
        });
        let repo_ok = b
            .extension_id
            .strip_prefix("skill-")
            .map(|name| repo_skill_path(home, name))
            .filter(|p| p.is_dir() && !p.is_symlink())
            .and_then(|p| package::digest_package(&p).ok())
            .as_deref()
            == Some(b.deployed_digest.as_str());
        if !backup_ok && !repo_ok {
            conflicts.push(format!(
                "{}: base backup and matching repo source unavailable; preserving",
                b.extension_id
            ));
            continue;
        }
        deploy_base.push(b.clone());
        preview_items.push(RestorePreviewItem {
            extension_id: b.extension_id.clone(),
            action: "restore".into(),
            current_scope: cur_hit.map(|c| c.scope.clone()),
            target_scope: Some(b.scope.clone()),
        });
    }

    let mcp_path = ag_mcp::config_path(home);
    let mut mcp_needs_restore = false;
    let mut mcp_expected_current_sha: Option<String> = None;
    let mut mcp_expected_current_existed = false;
    let mut mcp_action: Option<String> = None;
    if let Some(m) = &base_mcp {
        let mcp_current = ag_mcp::read_revision_result(&mcp_path)?;
        let current_sha = if mcp_current.exists {
            Some(mcp_current.sha256.as_str())
        } else {
            None
        };
        let original_state = if m.original_existed {
            current_sha == (!m.original_sha.is_empty()).then_some(m.original_sha.as_str())
        } else {
            current_sha.is_none()
        };
        let applied_state = if m.applied_sha.is_empty() {
            current_sha.is_none()
        } else {
            current_sha == Some(m.applied_sha.as_str())
        };
        if original_state {
            mcp_action = Some("keep".into());
        } else if applied_state {
            let backup_ok = if m.original_existed {
                let expected_original = m.original_sha.as_str();
                m.backup_path
                    .as_deref()
                    .map(Path::new)
                    .filter(|p| deploy::managed_work_path(home, p) && p.is_file())
                    .and_then(|p| std::fs::read(p).ok())
                    .is_some_and(|bytes| {
                        !expected_original.is_empty()
                            && ag_mcp::sha256_hex(&bytes) == expected_original
                    })
            } else {
                m.backup_path.is_none()
            };
            if !backup_ok {
                conflicts.push(
                    "antigravity-mcp: original backup missing or digest mismatch; preserving snapshot"
                        .into(),
                );
                mcp_action = Some("conflict".into());
            } else {
                mcp_needs_restore = true;
                mcp_expected_current_existed = !m.applied_sha.is_empty();
                mcp_expected_current_sha =
                    (!m.applied_sha.is_empty()).then(|| m.applied_sha.clone());
                mcp_action = Some("restore".into());
            }
        } else {
            conflicts.push(
                "antigravity-mcp: externally modified; preserving current file and snapshot".into(),
            );
            mcp_action = Some("conflict".into());
        }
    }

    Ok(RestoreAnalysis {
        base,
        current,
        base_mcp,
        remove_ids,
        remove_missing,
        deploy_base,
        conflicts,
        mcp_needs_restore,
        mcp_expected_current_sha,
        mcp_expected_current_existed,
        preview_items,
        mcp_action,
    })
}

fn restore_state_revision(
    home: &Path,
    conn: &Connection,
    analysis: Option<&RestoreAnalysis>,
) -> Result<String, String> {
    let base_snapshot = crate::database::dao::base_snapshot::try_get_base_snapshot_conn(conn, TOOL)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: snapshot read failed: {e}"))?;
    let deployments = dao::list_deployments_conn(conn).map_err(|e| e.to_string())?;
    let base_deployments = dao::list_base_deployments_conn(conn).map_err(|e| e.to_string())?;
    let base_mcp = dao::get_base_mcp_conn(conn, TOOL).map_err(|e| e.to_string())?;
    let mcp_path = ag_mcp::config_path(home);
    let mcp_rev = if base_mcp.is_some() {
        ag_mcp::read_revision_result(&mcp_path).ok()
    } else {
        None
    };
    let mut target_states = BTreeMap::new();
    for d in &deployments {
        target_states.insert(
            d.target_key.clone(),
            revision_target_state(Path::new(&d.target_key)),
        );
    }
    for b in &base_deployments {
        target_states
            .entry(b.target_key.clone())
            .or_insert_with(|| revision_target_state(Path::new(&b.target_key)));
    }
    let base_backups: Vec<serde_json::Value> = base_deployments
        .iter()
        .map(|b| {
            let digest = b.backup_path.as_deref().map(Path::new).and_then(|p| {
                deploy::managed_work_path(home, p)
                    .then(|| package::digest_package(p).ok())
                    .flatten()
            });
            serde_json::json!({
                "extensionId": b.extension_id,
                "backup": b.backup_path,
                "backupDigest": digest,
            })
        })
        .collect();
    let base_mcp_backup_sha = base_mcp.as_ref().and_then(|m| {
        m.backup_path
            .as_deref()
            .map(Path::new)
            .filter(|p| deploy::managed_work_path(home, p) && p.is_file())
            .and_then(|p| std::fs::read(p).ok())
            .map(|bytes| ag_mcp::sha256_hex(&bytes))
    });
    let analysis_payload = analysis.map(|a| {
        serde_json::json!({
            "previewItems": a.preview_items,
            "conflicts": a.conflicts,
            "removeIds": a.remove_ids,
            "removeMissing": a.remove_missing,
            "deployBase": a.deploy_base.iter().map(|b| &b.extension_id).collect::<Vec<_>>(),
            "mcpNeedsRestore": a.mcp_needs_restore,
            "mcpExpectedCurrentSha": a.mcp_expected_current_sha,
            "mcpExpectedCurrentExisted": a.mcp_expected_current_existed,
            "mcpAction": a.mcp_action,
        })
    });
    let payload = serde_json::json!({
        "kind": "restore",
        "baseSnapshot": base_snapshot,
        "deployments": deployments,
        "baseDeployments": base_deployments,
        "baseMcp": base_mcp,
        "mcpRevision": mcp_rev,
        "targets": target_states,
        "baseBackups": base_backups,
        "baseMcpBackupSha": base_mcp_backup_sha,
        "analysis": analysis_payload,
    });
    hash_revision_payload(&payload)
}

/// 只读恢复预览引擎（与 restore 共用同一分析）。
pub(crate) fn preview_restore_engine(
    home: &Path,
    conn: &Connection,
) -> Result<RestorePreview, String> {
    if has_unfinished_preset_step(conn)? {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset steps require recovery before preview; no writes performed"
                .into(),
        );
    }
    let has_snapshot = crate::database::dao::base_snapshot::try_get_base_snapshot_conn(conn, TOOL)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: snapshot read failed: {e}"))?
        .is_some();
    if !has_snapshot {
        return Ok(RestorePreview {
            preview_revision: Some(restore_state_revision(home, conn, None)?),
            ..Default::default()
        });
    }
    let analysis = analyze_restore(home, conn)?;
    let revision = restore_state_revision(home, conn, Some(&analysis))?;
    let touches_mcp = analysis.base_mcp.is_some()
        || analysis.mcp_needs_restore
        || !dao::get_preset_mcp_ownership_conn(conn, TOOL)
            .map_err(|e| e.to_string())?
            .is_empty();
    let has_manual_recovery = match dao::list_mcp_manual_recoveries_conn(conn) {
        Ok(list) => !list.is_empty(),
        Err(_) => true,
    };
    Ok(RestorePreview {
        items: analysis.preview_items,
        conflicts: analysis.conflicts,
        mcp_action: analysis.mcp_action,
        preview_revision: Some(revision),
        touches_mcp,
        mcp_manual_recovery_blocked: touches_mcp && has_manual_recovery,
    })
}

/// 只读恢复预览（生产入口）。
pub fn preview_antigravity_restore() -> Result<RestorePreview, String> {
    let _guard = super::actions::lock_skill_mutations();
    let home = dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME".to_string())?;
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    preview_restore_engine(&home, &conn)
}

/// 恢复默认引擎（可注入 home/conn 供隔离测试；生产入口加平台门）。
fn collect_detail_allowed(
    detail: &StepDetail,
    run_dir: &Path,
    out: &mut BTreeMap<PathBuf, Option<String>>,
) {
    if let Some(bp) = &detail.backup {
        let path = PathBuf::from(bp);
        if path.parent() == Some(run_dir) {
            let digest = detail.before.as_ref().map(|b| b.deployed_digest.clone());
            out.insert(path, digest);
        }
    }
    if let Some(bp) = &detail.mcp_original_backup {
        let path = PathBuf::from(bp);
        if path.parent() == Some(run_dir) {
            out.insert(path, detail.mcp_original_sha.clone());
        }
    }
}

fn collect_steps_allowed(steps: &[AppliedStep], run_dir: &Path) -> Vec<(PathBuf, Option<String>)> {
    let mut map = BTreeMap::new();
    for step in steps {
        collect_detail_allowed(&step.detail, run_dir, &mut map);
    }
    map.into_iter().collect()
}

fn collect_details_allowed(
    details: &[StepDetail],
    run_dir: &Path,
) -> Vec<(PathBuf, Option<String>)> {
    let mut map = BTreeMap::new();
    for detail in details {
        collect_detail_allowed(detail, run_dir, &mut map);
    }
    map.into_iter().collect()
}

fn cleanup_empty_dir_chain(mut dir: &Path, stop: &Path) {
    while dir.starts_with(stop) && dir != stop {
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                break
            }
            Err(_) => break,
        }
        let Some(parent) = dir.parent() else {
            break;
        };
        dir = parent;
    }
}

/// 删除一条已持久化记录的批次备份：必须位于本批次工作根内、非链接、摘要与记录一致。
fn cleanup_recorded_path(
    home: &Path,
    path: &Path,
    expected_digest: Option<&str>,
    allowed_root: &Path,
    errors: &mut Vec<String>,
) -> bool {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(e) => {
            errors.push(format!("{}: lstat failed: {e}; preserved", path.display()));
            return false;
        }
        Ok(_) => {}
    }
    if !deploy::managed_work_path(home, path)
        || path == allowed_root
        || !path.starts_with(allowed_root)
    {
        errors.push(format!(
            "{}: outside verified batch root {}; preserved",
            path.display(),
            allowed_root.display()
        ));
        return false;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => {
            errors.push(format!("{}: lstat failed: {e}; preserved", path.display()));
            return false;
        }
    };
    if meta.file_type().is_symlink() {
        errors.push(format!("{}: link; preserved", path.display()));
        return false;
    }
    let Some(expected) = expected_digest.filter(|d| !d.is_empty()) else {
        errors.push(format!("{}: no recorded digest; preserved", path.display()));
        return false;
    };
    let verified = if meta.is_dir() {
        package::digest_package(path).ok().as_deref() == Some(expected)
    } else if meta.is_file() {
        std::fs::read(path)
            .ok()
            .map(|b| ag_mcp::sha256_hex(&b) == expected)
            .unwrap_or(false)
    } else {
        false
    };
    if !verified {
        errors.push(format!(
            "{}: digest mismatch or unverified content; preserved",
            path.display()
        ));
        return false;
    }
    let res = if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    if let Err(e) = res {
        errors.push(format!("{}: {e}", path.display()));
        return false;
    }
    cleanup_empty_dir_chain(path.parent().unwrap_or(allowed_root), allowed_root);
    true
}

fn cleanup_batch_run_dir(
    home: &Path,
    run_dir: &Path,
    allowed: &[(PathBuf, Option<String>)],
    errors: &mut Vec<String>,
) {
    let work = deploy::work_root(home);
    let parent = run_dir.parent();
    let valid_parent = matches!(
        parent,
        Some(p) if p == work.join("preset-runs") || p == work.join("restore-runs")
    );
    if !valid_parent || !deploy::managed_work_path(home, run_dir) {
        errors.push(format!(
            "{}: run dir outside verified batch roots; preserved",
            run_dir.display()
        ));
        return;
    }
    match std::fs::symlink_metadata(run_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            errors.push(format!(
                "{}: lstat failed: {e}; preserved",
                run_dir.display()
            ));
            return;
        }
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            errors.push(format!("{}: link or non-dir; preserved", run_dir.display()));
            return;
        }
        Ok(_) => {}
    }
    let mut dedup = BTreeMap::new();
    for (path, digest) in allowed {
        dedup.insert(path.clone(), digest.clone());
    }
    for (path, digest) in dedup {
        if path.parent() != Some(run_dir) || path == run_dir {
            errors.push(format!(
                "{}: not a direct batch artifact of {}; preserved",
                path.display(),
                run_dir.display()
            ));
            continue;
        }
        let _ = cleanup_recorded_path(home, &path, digest.as_deref(), run_dir, errors);
    }
    match std::fs::remove_dir(run_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
            errors.push(format!(
                "{}: untracked content preserved",
                run_dir.display()
            ));
        }
        Err(e) => errors.push(format!("{}: {e}", run_dir.display())),
    }
    if let Some(parent) = parent {
        if let Err(e) = std::fs::remove_dir(parent) {
            if !matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) {
                errors.push(format!("{}: {e}", parent.display()));
            }
        }
    }
}

fn cleanup_base_entries(
    home: &Path,
    entries: &[(PathBuf, Option<String>)],
    errors: &mut Vec<String>,
    remove_root: bool,
) {
    let root = deploy::work_root(home).join("preset-base");
    let mut dedup = BTreeMap::new();
    for (path, digest) in entries {
        dedup.insert(path.clone(), digest.clone());
    }
    for (path, digest) in dedup {
        let _ = cleanup_recorded_path(home, &path, digest.as_deref(), &root, errors);
    }
    if !remove_root {
        return;
    }
    match std::fs::remove_dir(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
            errors.push(format!("{}: untracked content preserved", root.display()));
        }
        Err(e) => errors.push(format!("{}: {e}", root.display())),
    }
}

fn collect_base_entries_from_db(
    conn: &Connection,
    home: &Path,
) -> Result<Vec<(PathBuf, Option<String>)>, String> {
    let root = deploy::work_root(home).join("preset-base");
    let mut entries: Vec<(PathBuf, Option<String>)> = Vec::new();
    for b in dao::list_base_deployments_conn(conn).map_err(|e| e.to_string())? {
        if let Some(bp) = b.backup_path {
            let p = PathBuf::from(bp);
            if p.starts_with(&root) && p != root {
                entries.push((p, Some(b.deployed_digest)));
            }
        }
    }
    if let Some(m) = dao::get_base_mcp_conn(conn, TOOL).map_err(|e| e.to_string())? {
        if let Some(bp) = m.backup_path {
            let p = PathBuf::from(bp);
            if p.starts_with(&root) && p != root {
                let digest = if m.original_existed && !m.original_sha.is_empty() {
                    Some(m.original_sha)
                } else {
                    None
                };
                entries.push((p, digest));
            }
        }
    }
    Ok(entries)
}

fn cleanup_restore_run_dir(
    home: &Path,
    run_dir: &Path,
    allowed: &[(PathBuf, Option<String>)],
    target: &mut Vec<String>,
) {
    let mut errors = Vec::new();
    cleanup_batch_run_dir(home, run_dir, allowed, &mut errors);
    for e in errors {
        target.push(format!(
            "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: leftover files preserved: {e}"
        ));
    }
}

#[cfg(test)]
thread_local! {
    static RESTORE_RACE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_restore_race_hook() {
    RESTORE_RACE_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().take() {
            f();
        }
    });
}

#[cfg(test)]
thread_local! {
    static RESTORE_BEFORE_VERIFY_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_restore_before_verify_hook() {
    RESTORE_BEFORE_VERIFY_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().take() {
            f();
        }
    });
}

#[cfg(test)]
thread_local! {
    static APPLY_BEFORE_COMMIT_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_apply_before_commit_hook() {
    APPLY_BEFORE_COMMIT_HOOK.with(|hook| {
        if let Some(f) = hook.borrow_mut().take() {
            f();
        }
    });
}

fn restore_steps_unfinished(conn: &Connection) -> Result<usize, String> {
    let rows =
        dao::list_preset_progress_conn(conn, "__restore__", TOOL).map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .filter(|r| matches!(r.phase.as_str(), "prepared" | "applied" | "rollback_failed"))
        .count())
}

#[cfg(test)]
pub(crate) fn restore_preset_engine(
    home: &Path,
    conn: &Connection,
    enforce_platform_gate: bool,
) -> Result<crate::services::preset::RestoreResult, String> {
    restore_preset_engine_inner(home, conn, enforce_platform_gate, None)
}

pub(crate) fn restore_preset_engine_expected(
    home: &Path,
    conn: &Connection,
    enforce_platform_gate: bool,
    expected_revision: Option<&str>,
) -> Result<crate::services::preset::RestoreResult, String> {
    let mut res = restore_preset_engine_inner(home, conn, enforce_platform_gate, expected_revision);
    if let Err(ref e) = res {
        if e.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
            match dao::record_manual_recovery_from_error_conn(conn, e, expected_revision) {
                Ok(n) if n > 0 => {}
                Ok(_) => {
                    return Err(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 未解析到人工恢复记录; {e}"
                    ));
                }
                Err(db_err) => {
                    return Err(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 持久化人工恢复记录失败: {db_err}; {e}"
                    ));
                }
            }
        }
    } else if let Ok(ref mut out) = res {
        let mut persist_errs = Vec::new();
        for msg in &out.conflicts {
            if msg.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
                match dao::record_manual_recovery_from_error_conn(conn, msg, expected_revision) {
                    Ok(n) if n > 0 => {}
                    Ok(_) => persist_errs
                        .push("ANTIGRAVITY_DATABASE_READ_FAIL: 未解析到人工恢复记录".to_string()),
                    Err(db_err) => persist_errs.push(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 持久化人工恢复记录失败: {db_err}"
                    )),
                }
            }
        }
        if !persist_errs.is_empty() {
            out.conflicts.extend(persist_errs);
        }
        if !out.cleanup_warning_details.is_empty() {
            let _ = dao::record_cleanup_warnings_conn(conn, &out.cleanup_warning_details);
        }
    }
    res
}

fn restore_preset_engine_inner(
    home: &Path,
    conn: &Connection,
    enforce_platform_gate: bool,
    expected_revision: Option<&str>,
) -> Result<crate::services::preset::RestoreResult, String> {
    let has_snapshot = crate::database::dao::base_snapshot::try_get_base_snapshot_conn(conn, TOOL)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: snapshot read failed: {e}"))?
        .is_some();
    if expected_revision.is_some() && has_unfinished_preset_step(conn)? {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset steps require recovery before confirmed restore; no writes performed"
                .into(),
        );
    }
    if !has_snapshot {
        if let Some(expected) = expected_revision {
            let current = restore_state_revision(home, conn, None)?;
            if current != expected {
                return Err(
                    "ANTIGRAVITY_PREVIEW_STALE: restore preview changed before restore; zero writes"
                        .into(),
                );
            }
        }
        return Ok(crate::services::preset::RestoreResult::default());
    }
    ensure_no_toggle_job(conn)?;
    if !crate::database::dao::agent_tool::get_tool_enabled_checked_conn(conn, TOOL)? {
        return Err("W5_TOOL_DISABLED:antigravity".to_string());
    }
    if enforce_platform_gate && !super::skill_write_enabled() {
        let base_rows = dao::list_base_deployments_conn(conn).map_err(|e| e.to_string())?;
        let current_deps = dao::list_deployments_conn(conn).map_err(|e| e.to_string())?;
        if !base_rows.is_empty() || !current_deps.is_empty() || unfinished_preset_has_skill(conn)? {
            return Err(
                "ANTIGRAVITY_SKILL_WRITE_DISABLED: restore requires skill writes but platform skill write is closed; zero writes"
                    .into(),
            );
        }
    }
    if expected_revision.is_some() && has_unfinished_preset_step(conn)? {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset steps require recovery before confirmed restore; no writes performed"
                .into(),
        );
    }
    if let Some(expected) = expected_revision {
        let analysis_now = analyze_restore(home, conn)?;
        let current = restore_state_revision(home, conn, Some(&analysis_now))?;
        if current != expected {
            return Err(
                "ANTIGRAVITY_PREVIEW_STALE: restore preview changed before restore; zero writes"
                    .into(),
            );
        }
    }
    let _ = recover_unfinished_preset_engine(home, conn)?;
    let touches_mcp = has_active_mcp_base_conn(conn)?
        || !dao::get_preset_mcp_ownership_conn(conn, TOOL)
            .map_err(|e| e.to_string())?
            .is_empty();
    if touches_mcp {
        let recoveries = dao::list_mcp_manual_recoveries_conn(conn)
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"))?;
        if !recoveries.is_empty() {
            return Err(
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: unresolved MCP manual recovery; check preserved files and re-read config before restoring MCP"
                    .into(),
            );
        }
    }
    if crate::database::dao::base_snapshot::try_get_base_snapshot_conn(conn, TOOL)
        .map_err(|e| format!("ANTIGRAVITY_PRESET_READ_FAIL: snapshot read failed: {e}"))?
        .is_none()
    {
        return Ok(crate::services::preset::RestoreResult::default());
    }
    let analysis = analyze_restore(home, conn)?;
    if let Some(expected) = expected_revision {
        let current = restore_state_revision(home, conn, Some(&analysis))?;
        if current != expected {
            return Err(
                "ANTIGRAVITY_PREVIEW_STALE: restore preview changed during recovery; zero writes"
                    .into(),
            );
        }
    }
    let mut result = crate::services::preset::RestoreResult::default();
    if enforce_platform_gate
        && !super::skill_write_enabled()
        && (!analysis.base.is_empty()
            || !analysis.current.is_empty()
            || !analysis.remove_ids.is_empty()
            || !analysis.deploy_base.is_empty())
    {
        return Err(
            "ANTIGRAVITY_SKILL_WRITE_DISABLED: platform skill write closed; zero writes".into(),
        );
    }
    if !analysis.conflicts.is_empty() {
        result.conflicts = analysis.conflicts;
        return Ok(result);
    }
    let mcp_path = ag_mcp::config_path(home);
    let run_dir = deploy::work_root(home)
        .join("restore-runs")
        .join(run_token("restore"));
    let mut applied: Vec<AppliedStep> = Vec::new();
    let mut order = 0i64;
    let mut failure: Option<String> = None;
    let mut local_run_allowed: Vec<(PathBuf, Option<String>)> = Vec::new();

    for cur in analysis
        .current
        .iter()
        .filter(|c| analysis.remove_ids.contains(&c.extension_id))
    {
        order += 1;
        let name = cur.extension_id.strip_prefix("skill-").map(str::to_string);
        let planned_missing = match analysis.remove_missing.get(&cur.extension_id) {
            Some(v) => *v,
            None => {
                failure = Some(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: restore disable prestate missing from analysis; preserving",
                    cur.extension_id
                ));
                break;
            }
        };
        let (backup, before_missing) = if planned_missing {
            (None, true)
        } else {
            let prestate = match backup_target_before(
                home,
                &run_dir,
                &cur.extension_id,
                &PathBuf::from(&cur.target_key),
                &cur.deployed_digest,
            ) {
                Ok(b) => b,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            };
            if prestate.missing() {
                failure = Some(format!(
                    "{}: ANTIGRAVITY_DEPLOY_CONFLICT: planned restore disable target disappeared after precheck; preserving",
                    cur.extension_id
                ));
                break;
            }
            (prestate.backup(), false)
        };
        let detail = StepDetail {
            before: Some(cur.clone()),
            backup,
            name,
            skill_scope: Some(cur.scope.clone()),
            skill_target: Some(cur.target_key.clone()),
            skill_digest: Some(cur.deployed_digest.clone()),
            skill_expects_absent: Some(true),
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            target_missing_before: Some(before_missing),
            ..Default::default()
        };
        let pid = match log_step(
            conn,
            "__restore__",
            order,
            "restore_disable",
            &cur.extension_id,
            &detail,
        ) {
            Ok(pid) => pid,
            Err(e) => {
                failure = Some(format!("{}: progress log failed: {e}", cur.extension_id));
                break;
            }
        };
        #[cfg(test)]
        run_preset_before_disable_undeploy_hook(&cur.extension_id);
        let undeploy_res = if before_missing {
            deploy::undeploy_skill_with_missing_prestate_detail(home, conn, &cur.extension_id)
        } else {
            deploy::undeploy_skill_require_present_detail(home, conn, &cur.extension_id)
        };
        match undeploy_res {
            Ok((maybe_warn, maybe_detail)) => {
                if let Some(w) = maybe_warn {
                    result.cleanup_warnings.push(w);
                }
                if let Some(d) = maybe_detail {
                    result.cleanup_warning_details.push(d);
                }
                applied.push(AppliedStep {
                    progress_id: pid,
                    ext_id: cur.extension_id.clone(),
                    kind: AppliedKind::Skill,
                    detail: detail.clone(),
                });
                if let Err(e) = set_step_phase(conn, pid, "applied", &detail) {
                    failure = Some(format!(
                        "{}: progress update failed after disable: {e}",
                        cur.extension_id
                    ));
                    break;
                }
            }
            Err(e) => {
                applied.push(AppliedStep {
                    progress_id: pid,
                    ext_id: cur.extension_id.clone(),
                    kind: AppliedKind::Skill,
                    detail: detail.clone(),
                });
                failure = Some(format!("{}: {e}", cur.extension_id));
                break;
            }
        }
    }

    if failure.is_none() {
        for b in &analysis.deploy_base {
            order += 1;
            let Some(name) = b.extension_id.strip_prefix("skill-") else {
                failure = Some(format!("{}: invalid base skill id", b.extension_id));
                break;
            };
            let scope = match scope_from_str(&b.scope) {
                Some(s) => s,
                None => {
                    failure = Some(format!("{}: invalid base scope", b.extension_id));
                    break;
                }
            };
            let backup_source = b.backup_path.as_deref().map(PathBuf::from).filter(|p| {
                deploy::managed_work_path(home, p)
                    && p.is_dir()
                    && package::digest_package(p).ok().as_deref()
                        == Some(b.deployed_digest.as_str())
            });
            let source = match backup_source {
                Some(p) => p,
                None => {
                    let repo = repo_skill_path(home, name);
                    if package::digest_package(&repo).ok().as_deref()
                        != Some(b.deployed_digest.as_str())
                    {
                        failure = Some(format!(
                            "{}: restore source no longer matches base digest",
                            b.extension_id
                        ));
                        break;
                    }
                    repo
                }
            };
            let previous = match dao::get_deployment_conn(conn, &b.extension_id) {
                Ok(v) => v,
                Err(e) => {
                    failure = Some(format!("{}: deployment read failed: {e}", b.extension_id));
                    break;
                }
            };
            let target_missing = match &previous {
                Some(p) => match target_digest(Path::new(&p.target_key)) {
                    Ok(v) => v.is_none(),
                    Err(e) => {
                        failure = Some(format!("{}: {e}", b.extension_id));
                        break;
                    }
                },
                None => false,
            };
            let detail = StepDetail {
                before: previous.clone(),
                name: Some(name.to_string()),
                skill_scope: Some(b.scope.clone()),
                skill_target: Some(b.target_key.clone()),
                skill_digest: Some(b.deployed_digest.clone()),
                skill_revision: Some(previous.as_ref().map(|p| p.revision + 1).unwrap_or(1)),
                skill_expects_absent: Some(false),
                run_dir: Some(run_dir.to_string_lossy().to_string()),
                target_missing_before: Some(target_missing),
                ..Default::default()
            };
            let pid = match log_step(
                conn,
                "__restore__",
                order,
                "restore_deploy",
                &b.extension_id,
                &detail,
            ) {
                Ok(pid) => pid,
                Err(e) => {
                    failure = Some(format!("{}: progress log failed: {e}", b.extension_id));
                    break;
                }
            };
            let deploy_res = if let Some(prev) = previous.as_ref() {
                if prev.scope == b.scope && target_missing {
                    deploy::redeploy_missing_engine_expected_with_warning(
                        home,
                        conn,
                        &b.extension_id,
                        name,
                        scope,
                        &source,
                        &b.deployed_digest,
                    )
                } else {
                    applied.push(AppliedStep {
                        progress_id: pid,
                        ext_id: b.extension_id.clone(),
                        kind: AppliedKind::Skill,
                        detail: detail.clone(),
                    });
                    failure = Some(format!(
                        "{}: unexpected existing deployment during restore",
                        b.extension_id
                    ));
                    break;
                }
            } else {
                deploy::deploy_skill_engine_expected_with_warning(
                    home,
                    conn,
                    &b.extension_id,
                    name,
                    scope,
                    &source,
                    &b.deployed_digest,
                )
            };
            match deploy_res {
                Ok(outcome) => {
                    if let Some(w) = outcome.cleanup_warning {
                        result.cleanup_warnings.push(w);
                    }
                    if let Some(d) = outcome.cleanup_warning_detail {
                        result.cleanup_warning_details.push(d);
                    }
                    let after = match dao::get_deployment_conn(conn, &b.extension_id) {
                        Ok(v) => v,
                        Err(e) => {
                            applied.push(AppliedStep {
                                progress_id: pid,
                                ext_id: b.extension_id.clone(),
                                kind: AppliedKind::Skill,
                                detail: detail.clone(),
                            });
                            failure = Some(format!(
                                "{}: restored deployment readback failed: {e}",
                                b.extension_id
                            ));
                            break;
                        }
                    };
                    let matches_base = after.as_ref().is_some_and(|r| {
                        r.scope == b.scope
                            && r.target_key == b.target_key
                            && r.deployed_digest == b.deployed_digest
                            && target_digest(Path::new(&r.target_key))
                                .ok()
                                .flatten()
                                .as_deref()
                                == Some(b.deployed_digest.as_str())
                    });
                    let mut applied_detail = detail.clone();
                    applied_detail.after = after;
                    applied.push(AppliedStep {
                        progress_id: pid,
                        ext_id: b.extension_id.clone(),
                        kind: AppliedKind::Skill,
                        detail: applied_detail.clone(),
                    });
                    if !matches_base {
                        failure = Some(format!(
                            "{}: restored deployment does not match base digest/scope",
                            b.extension_id
                        ));
                        break;
                    }
                    result.restored_mam.push(b.extension_id.clone());
                    if let Err(e) = set_step_phase(conn, pid, "applied", &applied_detail) {
                        failure = Some(format!(
                            "{}: progress update failed after restore: {e}",
                            b.extension_id
                        ));
                        break;
                    }
                }
                Err(e) => {
                    applied.push(AppliedStep {
                        progress_id: pid,
                        ext_id: b.extension_id.clone(),
                        kind: AppliedKind::Skill,
                        detail: detail.clone(),
                    });
                    failure = Some(format!("{}: {e}", b.extension_id));
                    break;
                }
            }
        }
    }

    if failure.is_none() && analysis.mcp_needs_restore {
        if let Some(m) = &analysis.base_mcp {
            order += 1;
            // C-1：写前重新核对分析时的当前状态，防预检到写入之间的外部变更。
            let expected_cur_sha = analysis.mcp_expected_current_sha.clone();
            let expected_cur_existed = analysis.mcp_expected_current_existed;
            let precheck = match ag_mcp::read_revision_result(&mcp_path) {
                Ok(rev) => {
                    if expected_cur_existed {
                        rev.exists && Some(rev.sha256.as_str()) == expected_cur_sha.as_deref()
                    } else {
                        !rev.exists
                    }
                }
                Err(e) => {
                    failure = Some(format!("antigravity-mcp: precheck read failed: {e}"));
                    false
                }
            };
            if failure.is_none() && !precheck {
                failure = Some(
                    "ANTIGRAVITY_MCP_STALE_REVISION: MCP changed after precheck; preserving".into(),
                );
            }
            #[cfg(test)]
            if failure.is_none() {
                run_restore_race_hook();
            }
            let before_backup = run_dir.join("mcp-before-restore");
            let before_sha = if failure.is_none() {
                match ag_mcp::snapshot_to_backup(&mcp_path, &before_backup) {
                    Ok(v) => v,
                    Err(e) => {
                        failure = Some(format!(
                            "antigravity-mcp: snapshot before restore failed: {e}"
                        ));
                        None
                    }
                }
            } else {
                None
            };
            if let Some(sha) = &before_sha {
                local_run_allowed.push((before_backup.clone(), Some(sha.clone())));
            }
            if failure.is_none()
                && (before_sha.is_some() != expected_cur_existed
                    || before_sha.as_deref() != expected_cur_sha.as_deref())
            {
                failure = Some(
                    "ANTIGRAVITY_MCP_STALE_REVISION: MCP changed between precheck and backup; preserving"
                        .into(),
                );
            }
            if failure.is_none() {
                let before_existed = before_sha.is_some();
                let detail = StepDetail {
                    name: Some("mcp_config.json".into()),
                    mcp_original_backup: before_existed
                        .then(|| before_backup.to_string_lossy().to_string()),
                    mcp_original_existed: Some(before_existed),
                    mcp_original_sha: before_sha.clone(),
                    mcp_after_sha: m
                        .original_existed
                        .then(|| m.original_sha.clone())
                        .filter(|s| !s.is_empty()),
                    mcp_after_existed: Some(m.original_existed),
                    run_dir: Some(run_dir.to_string_lossy().to_string()),
                    ..Default::default()
                };
                let pid = match log_step(
                    conn,
                    "__restore__",
                    order,
                    "restore_mcp",
                    "antigravity-mcp",
                    &detail,
                ) {
                    Ok(pid) => pid,
                    Err(e) => {
                        failure = Some(format!("antigravity-mcp: progress log failed: {e}"));
                        0
                    }
                };
                if failure.is_none() {
                    let expected_original = m
                        .original_existed
                        .then_some(m.original_sha.as_str())
                        .filter(|s| !s.is_empty());
                    let restore_res = ag_mcp::restore_from_snapshot_if_current(
                        &mcp_path,
                        before_sha.as_deref(),
                        m.backup_path.as_deref().map(Path::new),
                        expected_original,
                    );
                    match restore_res {
                        Ok(()) => {
                            applied.push(AppliedStep {
                                progress_id: pid,
                                ext_id: "antigravity-mcp".into(),
                                kind: AppliedKind::Mcp,
                                detail: detail.clone(),
                            });
                            if let Err(e) = set_step_phase(conn, pid, "applied", &detail) {
                                failure = Some(format!(
                                    "antigravity-mcp: progress update failed after restore: {e}"
                                ));
                            }
                        }
                        Err(e) => {
                            if e.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
                                match dao::record_manual_recovery_from_error_conn(
                                    conn,
                                    &e,
                                    expected_revision,
                                ) {
                                    Ok(n) if n > 0 => {}
                                    Ok(_) => result.conflicts.push(
                                        "ANTIGRAVITY_DATABASE_READ_FAIL: 未解析到人工恢复记录"
                                            .to_string(),
                                    ),
                                    Err(db_err) => result.conflicts.push(format!(
                                        "ANTIGRAVITY_DATABASE_READ_FAIL: 持久化人工恢复记录失败: {db_err}"
                                    )),
                                }
                            } else {
                                applied.push(AppliedStep {
                                    progress_id: pid,
                                    ext_id: "antigravity-mcp".into(),
                                    kind: AppliedKind::Mcp,
                                    detail: detail.clone(),
                                });
                            }
                            failure = Some(format!("antigravity-mcp: {e}"));
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    if failure.is_none() {
        run_restore_before_verify_hook();
    }
    if failure.is_none() {
        if let Err(e) = verify_restore_skill_final_states(home, conn, &analysis) {
            failure = Some(e);
        }
    }
    if failure.is_none() {
        if let Err(e) = verify_restore_mcp_final_state(home, &analysis) {
            failure = Some(format!("antigravity-mcp: {e}"));
        }
    }

    if let Some(err) = failure {
        result.conflicts.push(err);
        let skip_mcp = result.conflicts.iter().any(|c| {
            c.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:")
                || c.contains("持久化人工恢复记录失败")
                || c.contains("未解析到人工恢复记录")
        });
        let clean =
            rollback_applied_with_mode(home, conn, &applied, &mut result.conflicts, skip_mcp);
        for d in &mut result.cleanup_warning_details {
            d.business_committed = false;
        }
        if clean {
            match restore_steps_unfinished(conn) {
                Ok(0) => {
                    cleanup_restore_run_dir(
                        home,
                        &run_dir,
                        &{
                            let mut allowed = collect_steps_allowed(&applied, &run_dir);
                            allowed.extend(local_run_allowed.clone());
                            allowed
                        },
                        &mut result.conflicts,
                    );
                }
                Ok(n) => result.conflicts.push(format!(
                    "ANTIGRAVITY_PRESET_COMMIT_FAIL: {n} unfinished restore step(s) remain; cleanup preserved"
                )),
                Err(e) => result.conflicts.push(format!(
                    "ANTIGRAVITY_PRESET_COMMIT_FAIL: restore status check failed: {e}; cleanup preserved"
                )),
            }
        }
        return Ok(result);
    }

    let active_preset = match crate::database::dao::base_snapshot::try_get_base_snapshot_conn(
        conn, TOOL,
    ) {
        Ok(Some((active, _))) => active,
        Ok(None) => None,
        Err(e) => {
            result.conflicts.push(format!(
                "ANTIGRAVITY_PRESET_READ_FAIL: snapshot read failed: {e}"
            ));
            let clean = rollback_applied(home, conn, &applied, &mut result.conflicts);
            for d in &mut result.cleanup_warning_details {
                d.business_committed = false;
            }
            if clean {
                match restore_steps_unfinished(conn) {
                    Ok(0) => {
                        cleanup_restore_run_dir(
                        home,
                        &run_dir,
                        &{
                            let mut allowed = collect_steps_allowed(&applied, &run_dir);
                            allowed.extend(local_run_allowed.clone());
                            allowed
                        },
                        &mut result.conflicts,
                    );
                    }
                    Ok(n) => result.conflicts.push(format!(
                        "ANTIGRAVITY_PRESET_COMMIT_FAIL: {n} unfinished restore step(s) remain; cleanup preserved"
                    )),
                    Err(e) => result.conflicts.push(format!(
                        "ANTIGRAVITY_PRESET_COMMIT_FAIL: restore status check failed: {e}; cleanup preserved"
                    )),
                }
            }
            return Ok(result);
        }
    };
    let restore_base_entries = collect_base_entries_from_db(conn, home)?;
    let destroy_res = (|| -> Result<(), String> {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM tool_base_snapshot_items WHERE tool_id = ?1",
            [TOOL],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM tool_base_snapshots WHERE tool_id = ?1", [TOOL])
            .map_err(|e| e.to_string())?;
        dao::delete_base_deployments_tx(&tx).map_err(|e| e.to_string())?;
        dao::delete_base_mcp_conn(&tx, TOOL).map_err(|e| e.to_string())?;
        dao::delete_preset_mcp_ownership_conn(&tx, TOOL).map_err(|e| e.to_string())?;
        if let Some(p) = &active_preset {
            let now = chrono::Utc::now().to_rfc3339();
            let id = format!("{p}-{TOOL}");
            tx.execute(
                "INSERT OR REPLACE INTO preset_applications (id, preset_id, agent_tool_id, applied_at, active) VALUES (?1, ?2, ?3, ?4, 0)",
                rusqlite::params![id, p, TOOL, now],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.execute(
            "UPDATE antigravity_preset_progress SET phase = 'committed'
             WHERE preset_id = '__restore__' AND tool_id = ?1 AND phase = 'applied'",
            [TOOL],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    })();
    if let Err(e) = destroy_res {
        result.conflicts.push(format!(
            "DB_SNAPSHOT_DESTROY_FAIL: snapshot destroy failed: {e}"
        ));
        let clean = rollback_applied(home, conn, &applied, &mut result.conflicts);
        for d in &mut result.cleanup_warning_details {
            d.business_committed = false;
        }
        if clean {
            match restore_steps_unfinished(conn) {
                Ok(0) => {
                    cleanup_restore_run_dir(
                        home,
                        &run_dir,
                        &{
                            let mut allowed = collect_steps_allowed(&applied, &run_dir);
                            allowed.extend(local_run_allowed.clone());
                            allowed
                        },
                        &mut result.conflicts,
                    );
                }
                Ok(n) => result.conflicts.push(format!(
                    "ANTIGRAVITY_PRESET_COMMIT_FAIL: {n} unfinished restore step(s) remain; cleanup preserved"
                )),
                Err(e) => result.conflicts.push(format!(
                    "ANTIGRAVITY_PRESET_COMMIT_FAIL: restore status check failed: {e}; cleanup preserved"
                )),
            }
        }
        return Ok(result);
    }
    let mut cleanup_errors = Vec::new();
    cleanup_base_entries(home, &restore_base_entries, &mut cleanup_errors, true);
    cleanup_batch_run_dir(
        home,
        &run_dir,
        &{
            let mut allowed = collect_steps_allowed(&applied, &run_dir);
            allowed.extend(local_run_allowed);
            allowed
        },
        &mut cleanup_errors,
    );
    for e in cleanup_errors {
        let (residue_path, reason) = match e.split_once(": ") {
            Some((p, r)) => (p.to_string(), r.to_string()),
            None => (run_dir.to_string_lossy().to_string(), e.clone()),
        };
        result.cleanup_warning_details.push(deploy::CleanupWarning {
            extension_id: TOOL.to_string(),
            operation: "restore_preset".to_string(),
            residue_path,
            reason,
            business_committed: true,
        });
        result.cleanup_warnings.push(format!(
            "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: leftover files preserved: {e}"
        ));
    }
    Ok(result)
}

pub fn restore_antigravity_with_revision(
    expected_revision: Option<&str>,
) -> Result<crate::services::preset::RestoreResult, String> {
    if expected_revision.is_none() {
        return Err(
            "ANTIGRAVITY_PREVIEW_REQUIRED: preview revision required before antigravity preset restore".into(),
        );
    }
    let _guard = super::actions::lock_skill_mutations();
    let home = dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME".to_string())?;
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    restore_preset_engine_expected(&home, &conn, true, expected_revision)
}

pub fn restore_antigravity() -> Result<crate::services::preset::RestoreResult, String> {
    restore_antigravity_with_revision(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::dao::preset as preset_dao;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        dao::ensure_tables_conn(&conn).unwrap();
        crate::database::dao::agent_tool::ensure_tool_rows_conn(&conn).unwrap();
        crate::database::dao::agent_tool::set_tool_enabled_conn(&conn, TOOL, true);
        conn
    }

    fn make_skill(home: &Path, name: &str, marker: &str) {
        let dir = home.join(".tuvis/skills").join(name);
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\n---\nbody"),
        )
        .unwrap();
        std::fs::write(dir.join("references/probe.txt"), marker).unwrap();
    }

    fn make_preset(
        conn: &Connection,
        name: &str,
        items: &[(&str, &str)],
        scopes: &[(&str, &str)],
    ) -> String {
        let item_vec: Vec<(String, String)> = items
            .iter()
            .map(|(id, k)| (id.to_string(), k.to_string()))
            .collect();
        let scope_map: BTreeMap<String, String> = scopes
            .iter()
            .map(|(id, s)| (id.to_string(), s.to_string()))
            .collect();
        preset_dao::create_preset_with_scopes_conn(
            conn,
            name,
            "",
            "tool",
            Some(TOOL),
            &item_vec,
            Some(&scope_map),
        )
        .unwrap()
    }

    #[test]
    fn agy_preset_resolve_scope_contract() {
        assert_eq!(
            resolve_scope(None, Some(Scope::CliOnly)).unwrap(),
            Scope::CliOnly
        );
        assert!(resolve_scope(None, None).is_err());
        assert_eq!(
            resolve_scope(Some(Scope::Shared), None).unwrap(),
            Scope::Shared
        );
        assert_eq!(
            resolve_scope(Some(Scope::Shared), Some(Scope::CliOnly)).unwrap(),
            Scope::Shared
        );
    }

    #[test]
    fn agy_preset_scope_persists_and_rejects_unassigned_legacy_without_scope() {
        let conn = mem();
        assert!(save_preset_scope(&conn, "p1", "skill-old", None).is_err());
        assert_eq!(
            save_preset_scope(&conn, "p1", "skill-old", Some(Scope::Shared)).unwrap(),
            Scope::Shared
        );
        assert_eq!(
            get_scope(&conn, "p1", "skill-old").unwrap().as_deref(),
            Some("shared")
        );
        dao::upsert_deployment_tx(
            &conn,
            &dao::DeploymentRecord {
                extension_id: "skill-new".into(),
                scope: "cliOnly".into(),
                target_key: "/h/x".into(),
                source_digest: "s".into(),
                deployed_digest: "d".into(),
                revision: 1,
            },
        )
        .unwrap();
        assert_eq!(
            save_preset_scope(&conn, "p1", "skill-new", None).unwrap(),
            Scope::CliOnly
        );
    }

    /// R2：预设保存非法 scope → 主表、条目、作用域全部不变。
    #[test]
    fn agy_preset_r2_invalid_scope_save_leaves_all_tables_unchanged() {
        let conn = mem();
        let scopes = BTreeMap::from([("skill-a".to_string(), "appOnly".to_string())]);
        let err = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "bad",
            "",
            "tool",
            Some(TOOL),
            &[("skill-a".into(), "skill".into())],
            Some(&scopes),
        )
        .unwrap_err();
        assert!(err.contains("INVALID_SCOPE"), "{err}");
        let presets: i64 = conn
            .query_row("SELECT COUNT(*) FROM presets", [], |r| r.get(0))
            .unwrap();
        let items: i64 = conn
            .query_row("SELECT COUNT(*) FROM preset_items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(presets, 0);
        assert_eq!(items, 0);
        assert!(dao::list_preset_scopes_conn(&conn, "bad")
            .unwrap()
            .is_empty());
    }

    /// R2：原有 A，应用仅含 B 的预设，再恢复 → A 恢复，B 撤销。
    #[test]
    fn agy_preset_r2_apply_b_then_restore_brings_a_back() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let p = make_preset(
            &conn,
            "only-b",
            &[("skill-b", "skill")],
            &[("skill-b", "shared")],
        );
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
        let progress = dao::list_preset_progress_conn(&conn, &p, TOOL).unwrap();
        assert!(!progress.is_empty(), "应用过程必须持久化进度");
        assert!(progress.iter().all(|r| r.phase == "committed"));
        assert!(Scope::Shared.dir(home).join("b").is_dir());
        assert!(!Scope::Shared.dir(home).join("a").exists());
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
        assert!(Scope::Shared.dir(home).join("a").is_dir(), "原 A 恢复");
        assert!(!Scope::Shared.dir(home).join("b").exists(), "预设 B 撤销");
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none());
    }

    /// R2：原 A 为仅 CLI，预设改为共享，再恢复 → A 恢复仅 CLI。
    #[test]
    fn agy_preset_r2_restore_returns_original_scope_cli_only() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::CliOnly,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let p = make_preset(
            &conn,
            "share-a",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
        assert!(Scope::Shared.dir(home).join("a").is_dir());
        assert!(!Scope::CliOnly.dir(home).join("a").exists());
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
        assert!(Scope::CliOnly.dir(home).join("a").is_dir());
        assert!(!Scope::Shared.dir(home).join("a").exists());
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(rec.scope, "cliOnly");
    }

    /// R2/R4：应用含 A/B/C 与 MCP 的预设，MCP 第一项成功、第二项失败 →
    /// 技能全部恢复至执行前，MCP 第一项也回滚。
    #[test]
    fn agy_preset_r2_r4_mid_apply_failure_rolls_back_skills_and_mcp() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        for n in ["a", "b", "c", "old"] {
            make_skill(home, n, &format!("{n}-v1"));
        }
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-old",
            "old",
            Scope::Shared,
            &repo_skill_path(home, "old"),
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        for n in ["m1", "m2"] {
            std::fs::write(
                home.join(format!(".tuvis/mcp/{n}.json")),
                r#"{"command":"demo"}"#,
            )
            .unwrap();
        }
        let item_vec: Vec<(String, String)> = vec![
            ("skill-a".into(), "skill".into()),
            ("skill-b".into(), "skill".into()),
            ("skill-c".into(), "skill".into()),
            ("mcp-m1".into(), "mcp".into()),
            ("mcp-m2".into(), "mcp".into()),
        ];
        let scopes = BTreeMap::from([
            ("skill-a".into(), "shared".into()),
            ("skill-b".into(), "shared".into()),
            ("skill-c".into(), "shared".into()),
        ]);
        let p = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "abc-mcp",
            "",
            "tool",
            Some(TOOL),
            &item_vec,
            Some(&scopes),
        )
        .unwrap();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let res = apply_preset_engine_inner(home, &conn, &p, false, None, &|path, rev, op| {
            let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 1 {
                return Err("ANTIGRAVITY_MCP_WRITE_TMP: injected failure".into());
            }
            ag_mcp::write_config(path, rev, op)
        })
        .unwrap();
        assert!(!res.failures.is_empty(), "应报告失败");
        assert!(
            res.conflicts.is_empty(),
            "回滚不应冲突: {:?}",
            res.conflicts
        );
        let progress = dao::list_preset_progress_conn(&conn, &p, TOOL).unwrap();
        assert!(
            progress.iter().any(|r| r.phase == "rolled_back"),
            "持久化进度应记录已逆序回滚: {progress:?}"
        );
        assert!(Scope::Shared.dir(home).join("old").is_dir());
        assert!(!Scope::Shared.dir(home).join("a").exists());
        assert!(!Scope::Shared.dir(home).join("b").exists());
        assert!(!Scope::Shared.dir(home).join("c").exists());
        assert!(dao::get_deployment_conn(&conn, "skill-old")
            .unwrap()
            .is_some());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        let mcp_after = std::fs::read(ag_mcp::config_path(home));
        assert!(
            mcp_after
                .as_deref()
                .map(|b| !String::from_utf8_lossy(b).contains("m1"))
                .unwrap_or(true),
            "MCP 成功步骤也必须回滚"
        );
    }

    /// R4：Skill 部署成功但 MCP 写入失败 → 整体回滚（零残留）。
    #[test]
    fn agy_preset_r4_skill_success_mcp_failure_rolls_back_all() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let p = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "skill-mcp",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-a".into(), "skill".into()),
                ("mcp-m1".into(), "mcp".into()),
            ],
            Some(&BTreeMap::from([("skill-a".into(), "shared".into())])),
        )
        .unwrap();
        let res = apply_preset_engine_inner(home, &conn, &p, false, None, &|_, _, _| {
            Err("ANTIGRAVITY_MCP_WRITE_TMP: simulated write failure".into())
        })
        .unwrap();
        assert!(!res.failures.is_empty());
        assert!(res.conflicts.is_empty(), "{:?}", res.conflicts);
        assert!(!Scope::Shared.dir(home).join("a").exists());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        assert!(!ag_mcp::config_path(home).exists());
    }

    /// R2：无预设时禁用工具再启用 → 原有分配完整恢复（含原作用域）。
    #[test]
    fn agy_preset_r2_tool_disable_enable_restores_original_scopes() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        for n in ["a", "b"] {
            make_skill(home, n, n);
        }
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-b",
            "b",
            Scope::CliOnly,
            &repo_skill_path(home, "b"),
        )
        .unwrap();
        let errs = super::super::actions::disable_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!Scope::Shared.dir(home).join("a").exists());
        assert!(!Scope::CliOnly.dir(home).join("b").exists());
        let errs = super::super::actions::rebuild_all_deployments_engine(home, &conn, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(Scope::Shared.dir(home).join("a").is_dir());
        assert!(Scope::CliOnly.dir(home).join("b").is_dir());
        let r = dao::get_deployment_conn(&conn, "skill-b").unwrap().unwrap();
        assert_eq!(r.scope, "cliOnly");
    }

    /// R2：恢复期间发生外部修改 → 保留外改和恢复记录（快照不销毁）。
    #[test]
    fn agy_preset_r2_restore_external_modification_preserved_and_snapshot_kept() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let p = make_preset(
            &conn,
            "only-b",
            &[("skill-b", "skill")],
            &[("skill-b", "shared")],
        );
        apply_preset_engine(home, &conn, &p, false).unwrap();
        let b_target = Scope::Shared.dir(home).join("b");
        std::fs::write(b_target.join("references/probe.txt"), "USER-EDIT").unwrap();
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(!restored.conflicts.is_empty(), "应报告外改冲突");
        assert_eq!(
            std::fs::read_to_string(b_target.join("references/probe.txt")).unwrap(),
            "USER-EDIT"
        );
        assert!(
            crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some(),
            "恢复未完成不得销毁基底快照"
        );
    }
    #[test]
    fn agy_preset_r4_plugin_preset_rejected_zero_writes() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let p = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "plugin-mixed",
            "",
            "tool",
            Some(TOOL),
            &[("plugin-x".into(), "plugin".into())],
            Some(&BTreeMap::new()),
        )
        .unwrap();
        let err = apply_preset_engine(home, &conn, &p, false).unwrap_err();
        assert!(err.contains("KIND_UNSUPPORTED"), "{err}");
        assert!(
            crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none(),
            "插件预设零写入不产生快照"
        );
        assert!(!Scope::Shared.dir(home).join("a").exists());
    }

    #[test]
    fn agy_preset_r4_mixed_mcp_apply_and_restore_original_file() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"},"m1":{"command":"old","disabled":true}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "mixed",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-a".into(), "skill".into()),
                ("mcp-m1".into(), "mcp".into()),
            ],
            Some(&BTreeMap::from([("skill-a".into(), "shared".into())])),
        )
        .unwrap();
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert!(after["mcpServers"]["m1"].get("disabled").is_none());
        assert_eq!(after["mcpServers"]["native"]["command"], "keep");
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
        assert_eq!(
            std::fs::read_to_string(&mcp_path).unwrap(),
            original,
            "恢复默认还原原 MCP 文件"
        );
        assert!(!Scope::Shared.dir(home).join("a").exists());
    }

    #[test]
    fn agy_preset_r2_r4_pure_skill_then_mixed_captures_mcp_base_and_restores() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        // 基底原有技能 A（应用纯 Skill 预设前已在场）
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        // 首次纯 Skill 预设：建立基底，但尚无 MCP 基底记录
        let p_skill = make_preset(
            &conn,
            "skill-only",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let res = apply_preset_engine(home, &conn, &p_skill, false).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
        assert!(dao::get_base_mcp_conn(&conn, TOOL).unwrap().is_none());
        // 第二次为含 MCP 的预设：必须独立补建 MCP 基底
        let p_mixed = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "mixed",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-b".into(), "skill".into()),
                ("mcp-m1".into(), "mcp".into()),
            ],
            Some(&BTreeMap::from([("skill-b".into(), "shared".into())])),
        )
        .unwrap();
        let res = apply_preset_engine(home, &conn, &p_mixed, false).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
        assert!(dao::get_base_mcp_conn(&conn, TOOL).unwrap().is_some());
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert_eq!(after["mcpServers"]["m1"]["command"], "demo");
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
        assert_eq!(std::fs::read_to_string(&mcp_path).unwrap(), original);
        assert!(Scope::Shared.dir(home).join("a").is_dir());
        assert!(!Scope::Shared.dir(home).join("b").exists());
    }

    #[test]
    fn agy_preset_r2_r4_restore_rejects_corrupt_mcp_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "mixed",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-a".into(), "skill".into()),
                ("mcp-m1".into(), "mcp".into()),
            ],
            Some(&BTreeMap::from([("skill-a".into(), "shared".into())])),
        )
        .unwrap();
        apply_preset_engine(home, &conn, &p, false).unwrap();
        let base_mcp = dao::get_base_mcp_conn(&conn, TOOL).unwrap().unwrap();
        let backup = base_mcp.backup_path.clone().unwrap();
        std::fs::write(&backup, b"corrupted").unwrap();
        let current_before = std::fs::read(&mcp_path).unwrap();
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(!restored.conflicts.is_empty(), "损坏备份必须报告冲突");
        assert_eq!(std::fs::read(&mcp_path).unwrap(), current_before);
        assert!(
            crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some(),
            "备份校验失败不得销毁基底"
        );
    }

    #[test]
    fn agy_preset_r2_r4_mac_gate_covers_disable_skills() {
        if super::super::skill_write_enabled() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        // 绕过平台门用引擎预置已部署技能
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{}}"#).unwrap();
        let before = std::fs::read(&mcp_path).unwrap();
        // 纯 MCP 预设不含 skill 项，但差集会停用既有 skill 部署 → 仍受平台写入门约束
        let p = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "mcp-only",
            "",
            "tool",
            Some(TOOL),
            &[("mcp-m1".into(), "mcp".into())],
            Some(&BTreeMap::new()),
        )
        .unwrap();
        let err = apply_preset_engine(home, &conn, &p, true).unwrap_err();
        assert!(err.contains("SKILL_WRITE_DISABLED"), "{err}");
        assert!(Scope::Shared.dir(home).join("a").is_dir());
        assert_eq!(std::fs::read(&mcp_path).unwrap(), before);
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none());
    }

    #[test]
    fn agy_preset_r3_recover_unfinished_progress_rolls_back_skill_and_mcp() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "b", "B1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-b",
            "b",
            Scope::Shared,
            &repo_skill_path(home, "b"),
        )
        .unwrap();
        let digest = package::digest_package(&repo_skill_path(home, "b")).unwrap();
        let detail = StepDetail {
            before: None,
            name: Some("b".into()),
            skill_scope: Some("shared".into()),
            skill_target: Some(
                Scope::Shared
                    .dir(home)
                    .join("b")
                    .to_string_lossy()
                    .to_string(),
            ),
            skill_digest: Some(digest),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "crash-preset",
            TOOL,
            1,
            "deploy",
            "skill-b",
            "applied",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        let msgs = recover_unfinished_preset_engine(home, &conn).unwrap();
        assert!(msgs.iter().any(|m| m.contains("rolled back")), "{msgs:?}");
        assert!(!Scope::Shared.dir(home).join("b").exists());
        assert!(dao::get_deployment_conn(&conn, "skill-b")
            .unwrap()
            .is_none());
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert!(rows.iter().all(|r| r.phase == "rolled_back"));
    }

    #[test]
    fn agy_preset_r3_recover_unfinished_mcp_prepared_restores_original() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = br#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let backup = deploy::work_root(home)
            .join("preset-runs")
            .join("mcp-original");
        let original_sha = ag_mcp::snapshot_to_backup(&mcp_path, &backup)
            .unwrap()
            .unwrap();
        // 模拟写入已发生但进度仍停在 prepared（崩溃窗口）
        std::fs::write(
            &mcp_path,
            r#"{"mcpServers":{"native":{"command":"keep"},"m1":{"command":"demo"}}}"#,
        )
        .unwrap();
        let after_sha = ag_mcp::sha256_hex(&std::fs::read(&mcp_path).unwrap());
        // 建立带激活预设的基底，避免恢复流程销毁不属于本次崩溃的基底
        crate::database::dao::base_snapshot::save_base_snapshot_conn(
            &conn,
            TOOL,
            Some("p-active"),
            &[],
        )
        .unwrap();
        let detail = StepDetail {
            name: Some("m1".into()),
            mcp_original_backup: Some(backup.to_string_lossy().to_string()),
            mcp_original_existed: Some(true),
            mcp_original_sha: Some(original_sha),
            mcp_after_sha: Some(after_sha),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "crash-mcp",
            TOOL,
            1,
            "mcp_create",
            "mcp-m1",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        recover_unfinished_preset_engine(home, &conn).unwrap();
        assert_eq!(std::fs::read(&mcp_path).unwrap(), original.to_vec());
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some());
    }

    #[test]
    fn agy_preset_r2_restore_rejects_changed_repo_version_without_base_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::CliOnly,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let p = make_preset(
            &conn,
            "only-b",
            &[("skill-b", "skill")],
            &[("skill-b", "shared")],
        );
        apply_preset_engine(home, &conn, &p, false).unwrap();
        let base_rows = dao::list_base_deployments_conn(&conn).unwrap();
        for b in &base_rows {
            if let Some(p) = &b.backup_path {
                let path = PathBuf::from(p);
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(path);
                } else {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        // 仓库版本更新为不同内容：不得用新版本冒充基底旧版本
        std::fs::write(
            repo_skill_path(home, "a").join("references/probe.txt"),
            "A2",
        )
        .unwrap();
        let preview = preview_restore_engine(home, &conn).unwrap();
        assert!(!preview.conflicts.is_empty());
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(!restored.conflicts.is_empty());
        assert!(!Scope::CliOnly.dir(home).join("a").exists());
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some());
    }

    #[test]
    fn agy_preset_r2_r4_external_mcp_edit_not_claimed_by_next_preset() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        for n in ["m1", "m2"] {
            std::fs::write(
                home.join(format!(".tuvis/mcp/{n}.json")),
                r#"{"command":"demo"}"#,
            )
            .unwrap();
        }
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p1 = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "p1",
            "",
            "tool",
            Some(TOOL),
            &[("mcp-m1".into(), "mcp".into())],
            Some(&BTreeMap::new()),
        )
        .unwrap();
        apply_preset_engine(home, &conn, &p1, false).unwrap();
        // 用户外部添加独立服务
        let user_edit = r#"{"mcpServers":{"native":{"command":"keep"},"m1":{"command":"demo"},"user":{"command":"own"}}}"#;
        std::fs::write(&mcp_path, user_edit).unwrap();
        // P2 含 Skill 与 MCP：必须零写入拒绝，不得认领外部修改
        let p2 = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "p2",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-a".into(), "skill".into()),
                ("mcp-m2".into(), "mcp".into()),
            ],
            Some(&BTreeMap::from([("skill-a".into(), "shared".into())])),
        )
        .unwrap();
        let err = apply_preset_engine(home, &conn, &p2, false).unwrap_err();
        assert!(err.contains("STALE_REVISION"), "{err}");
        assert_eq!(std::fs::read_to_string(&mcp_path).unwrap(), user_edit);
        assert!(!Scope::Shared.dir(home).join("a").exists());
        // 恢复默认也必须识别外改并保留现场
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(!restored.conflicts.is_empty());
        assert_eq!(std::fs::read_to_string(&mcp_path).unwrap(), user_edit);
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some());
        let _ = make_skill;
        let _ = "b";
    }

    #[test]
    fn agy_preset_r2_r4_restore_journals_mcp_step_and_cleans_after_commit() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "mixed",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-a".into(), "skill".into()),
                ("mcp-m1".into(), "mcp".into()),
            ],
            Some(&BTreeMap::from([("skill-a".into(), "shared".into())])),
        )
        .unwrap();
        apply_preset_engine(home, &conn, &p, false).unwrap();
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        let mcp_rows: Vec<_> = rows
            .iter()
            .filter(|r| r.preset_id == "__restore__" && r.action == "restore_mcp")
            .collect();
        assert_eq!(mcp_rows.len(), 1);
        assert_eq!(mcp_rows[0].phase, "committed");
        assert!(!deploy::work_root(home).join("restore-runs").exists());
        assert!(!deploy::work_root(home).join("preset-base").exists());
    }

    #[test]
    fn agy_preset_c1_restore_rechecks_mcp_between_precheck_and_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let p = make_preset(
            &conn,
            "mixed-race",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        apply_preset_engine(home, &conn, &p, false).unwrap();
        let external =
            br#"{"mcpServers":{"native":{"command":"keep"},"external":{"command":"x"}}}"#;
        let hook_home = home.to_path_buf();
        let hook_bytes = external.to_vec();
        RESTORE_RACE_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::write(ag_mcp::config_path(&hook_home), &hook_bytes).unwrap();
            }));
        });
        let res = restore_preset_engine(home, &conn, false).unwrap();
        assert!(
            res.conflicts
                .iter()
                .any(|c| c.contains("ANTIGRAVITY_MCP_STALE_REVISION")),
            "{:?}",
            res.conflicts
        );
        assert_eq!(std::fs::read(&mcp_path).unwrap(), external.to_vec());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(!deploy::work_root(home).join("restore-runs").exists());
    }

    #[test]
    fn agy_preset_c2_c4_apply_error_after_mcp_side_effect_is_rolled_back() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p = make_preset(
            &conn,
            "mixed-ack",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        let original_bytes = original.as_bytes().to_vec();
        let mcp_for_hook = mcp_path.clone();
        let res = apply_preset_engine_inner(home, &conn, &p, false, None, &move |path, rev, op| {
            ag_mcp::write_config(path, rev, op)?;
            assert_ne!(
                std::fs::read(&mcp_for_hook).unwrap(),
                original_bytes,
                "真实写入必须先发生副作用再模拟回执丢失"
            );
            Err("ANTIGRAVITY_MCP_WRITE_FAIL: simulated ack lost after side effect".into())
        })
        .unwrap();
        assert!(!res.failures.is_empty());
        assert_eq!(std::fs::read(&mcp_path).unwrap(), original.as_bytes());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none());
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert!(rows.iter().all(|r| r.phase == "rolled_back"), "{rows:?}");
        assert!(!deploy::work_root(home).join("preset-runs").exists());
    }

    #[test]
    fn agy_preset_c3_setup_failure_marks_header_rolled_back_without_deleting_log() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let work = deploy::work_root(home);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("preset-base"), b"blocker").unwrap();
        let p = make_preset(
            &conn,
            "setup-fail",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let err = apply_preset_engine(home, &conn, &p, false).unwrap_err();
        assert!(!err.is_empty());
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].action, "run_start");
        assert_eq!(rows[0].phase, "rolled_back");
        assert!(!work.join("preset-runs").exists());
        assert_eq!(std::fs::read(work.join("preset-base")).unwrap(), b"blocker");
    }

    #[test]
    fn agy_preset_c3_ic_missing_rollback_source_preserves_current_deployment() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let current = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let mut before = current.clone();
        before.deployed_digest =
            "0000000000000000000000000000000000000000000000000000000000000000".into();
        let err = restore_skill_prestate(home, &conn, "skill-a", &before, None).unwrap_err();
        assert!(err.contains("rollback source"), "{err}");
        let still = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(still.deployed_digest, current.deployed_digest);
        assert!(Scope::Shared.dir(home).join("a").is_dir());
    }

    #[test]
    fn agy_preset_ma_recovery_cleans_recorded_run_dir_after_transaction() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let run_dir = deploy::work_root(home)
            .join("preset-runs")
            .join("run-clean");
        std::fs::create_dir_all(&run_dir).unwrap();
        let backup = run_dir.join("mcp-original");
        std::fs::write(&backup, b"x").unwrap();
        let detail = StepDetail {
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            mcp_original_backup: Some(backup.to_string_lossy().to_string()),
            mcp_original_sha: Some(ag_mcp::sha256_hex(b"x")),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "crash-clean",
            TOOL,
            0,
            "run_start",
            "__run__",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        recover_unfinished_preset_engine(home, &conn).unwrap();
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert_eq!(rows[0].phase, "rolled_back");
        assert!(!run_dir.exists());
        assert!(!deploy::work_root(home).join("preset-runs").exists());
    }

    #[test]
    fn agy_preset_inew1_unsubmitted_scopes_preserve_and_explicit_empty_clears() {
        let conn = mem();
        let scopes = BTreeMap::from([
            ("skill-a".to_string(), "shared".to_string()),
            ("skill-b".to_string(), "cliOnly".to_string()),
        ]);
        let id = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "scoped",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-a".into(), "skill".into()),
                ("skill-b".into(), "skill".into()),
            ],
            Some(&scopes),
        )
        .unwrap();
        preset_dao::update_preset_with_scopes_conn(
            &conn,
            &id,
            "renamed",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-a".into(), "skill".into()),
                ("skill-b".into(), "skill".into()),
            ],
            None,
        )
        .unwrap();
        assert_eq!(
            preset_dao::get_preset_antigravity_scopes(&conn, &id),
            vec![
                ("skill-a".into(), "shared".into()),
                ("skill-b".into(), "cliOnly".into())
            ]
        );
        preset_dao::update_preset_with_scopes_conn(
            &conn,
            &id,
            "renamed",
            "",
            "tool",
            Some(TOOL),
            &[("skill-a".into(), "skill".into())],
            None,
        )
        .unwrap();
        assert_eq!(
            preset_dao::get_preset_antigravity_scopes(&conn, &id),
            vec![("skill-a".into(), "shared".into())]
        );
        preset_dao::update_preset_with_scopes_conn(
            &conn,
            &id,
            "renamed",
            "",
            "tool",
            Some(TOOL),
            &[("skill-a".into(), "skill".into())],
            Some(&BTreeMap::new()),
        )
        .unwrap();
        assert!(preset_dao::get_preset_antigravity_scopes(&conn, &id).is_empty());
    }

    #[test]
    fn agy_preset_c3_cleanup_refuses_when_prepared_step_remains() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let run_dir = deploy::work_root(home).join("preset-runs").join("run-keep");
        std::fs::create_dir_all(&run_dir).unwrap();
        let p = make_preset(
            &conn,
            "clean-block",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let header_detail = StepDetail {
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            ..Default::default()
        };
        let header_id = log_step(&conn, &p, 0, "run_start", "__run__", &header_detail).unwrap();
        let detail = StepDetail {
            skill_scope: Some("shared".into()),
            skill_target: Some(
                Scope::Shared
                    .dir(home)
                    .join("a")
                    .to_string_lossy()
                    .to_string(),
            ),
            skill_digest: Some("d".into()),
            skill_revision: Some(1),
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            ..Default::default()
        };
        log_step(&conn, &p, 1, "deploy", "skill-a", &detail).unwrap();
        let mut result = crate::services::preset::ApplyResult::default();
        let cleaned = cleanup_failed_apply(
            home,
            &conn,
            header_id,
            &p,
            false,
            false,
            &[],
            &run_dir,
            &[],
            &mut result,
        );
        assert!(!cleaned);
        assert!(!result.conflicts.is_empty());
        assert!(run_dir.exists(), "存在未收尾步骤时不得清理运行目录");
    }

    fn prepare_rollback_step_fixture(
        home: &Path,
        conn: &Connection,
    ) -> (dao::DeploymentRecord, dao::DeploymentRecord, PathBuf) {
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let before = dao::get_deployment_conn(conn, "skill-a").unwrap().unwrap();
        let backup = deploy::work_root(home)
            .join("preset-runs")
            .join("rollback-fixture")
            .join("old-a");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        package::copy_package(Path::new(&before.target_key), &backup).unwrap();
        // 更新仓库到 A2 并重新部署为 after 状态
        std::fs::write(repo.join("references/probe.txt"), "A2").unwrap();
        deploy::deploy_skill_engine(home, conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let after = dao::get_deployment_conn(conn, "skill-a").unwrap().unwrap();
        (before, after, backup)
    }

    #[test]
    fn agy_preset_cnew2_recovery_after_current_removed_restores_previous_from_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let (before, after, backup) = prepare_rollback_step_fixture(home, &conn);
        let detail = StepDetail {
            before: Some(before.clone()),
            backup: Some(backup.to_string_lossy().to_string()),
            after: Some(after.clone()),
            skill_scope: Some(after.scope.clone()),
            skill_target: Some(after.target_key.clone()),
            skill_digest: Some(after.deployed_digest.clone()),
            skill_revision: Some(after.revision),
            skill_expects_absent: Some(false),
            rollback_stage: Some("removing_current".into()),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "rollback-crash",
            TOOL,
            1,
            "deploy",
            "skill-a",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        // 模拟撤销当前部署后进程退出
        deploy::undeploy_skill(home, &conn, "skill-a").unwrap();
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        recover_unfinished_preset_engine(home, &conn).unwrap();
        let restored = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(restored.scope, before.scope);
        assert_eq!(restored.deployed_digest, before.deployed_digest);
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("a/references/probe.txt"))
                .unwrap(),
            "A1"
        );
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert_eq!(rows[0].phase, "rolled_back");
    }

    #[test]
    fn agy_preset_cnew2_recovery_accepts_restored_previous_with_reset_revision() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let current = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let mut before = current.clone();
        before.revision += 50; // 模拟恢复后的 revision 与旧记录不一致
        let detail = StepDetail {
            before: Some(before),
            after: Some(current.clone()),
            skill_scope: Some(current.scope.clone()),
            skill_target: Some(current.target_key.clone()),
            skill_digest: Some(current.deployed_digest.clone()),
            skill_revision: Some(current.revision),
            rollback_stage: Some("restoring_previous".into()),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "rollback-rev",
            TOOL,
            1,
            "deploy",
            "skill-a",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        let before_bytes =
            std::fs::read(Scope::Shared.dir(home).join("a/references/probe.txt")).unwrap();
        recover_unfinished_preset_engine(home, &conn).unwrap();
        assert_eq!(
            std::fs::read(Scope::Shared.dir(home).join("a/references/probe.txt")).unwrap(),
            before_bytes
        );
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert_eq!(rows[0].phase, "rolled_back");
    }

    #[test]
    fn agy_preset_inew2_failed_mixed_preset_removes_new_mcp_base_keeps_skill_base() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{"native":{"command":"keep"}}}"#).unwrap();
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let p_skill = make_preset(
            &conn,
            "skill-only",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        apply_preset_engine(home, &conn, &p_skill, false).unwrap();
        assert!(dao::get_base_mcp_conn(&conn, TOOL).unwrap().is_none());
        let p_mixed = preset_dao::create_preset_with_scopes_conn(
            &conn,
            "mixed-fail",
            "",
            "tool",
            Some(TOOL),
            &[
                ("skill-b".into(), "skill".into()),
                ("mcp-m1".into(), "mcp".into()),
            ],
            Some(&BTreeMap::from([("skill-b".into(), "shared".into())])),
        )
        .unwrap();
        let res = apply_preset_engine_inner(home, &conn, &p_mixed, false, None, &|_, _, _| {
            Err("ANTIGRAVITY_MCP_WRITE_FAIL: simulated before write".into())
        })
        .unwrap();
        assert!(!res.failures.is_empty());
        assert!(
            dao::get_base_mcp_conn(&conn, TOOL).unwrap().is_none(),
            "本次失败新增的 MCP 基底必须移除"
        );
        assert!(
            crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some(),
            "此前有效的 Skill 基底必须保留"
        );
        assert!(!deploy::work_root(home)
            .join("preset-base/mcp-original")
            .exists());
        assert_eq!(
            std::fs::read(&mcp_path).unwrap(),
            br#"{"mcpServers":{"native":{"command":"keep"}}}"#
        );
    }

    #[test]
    fn agy_preset_inew4_noop_mcp_commit_rechecks_external_change() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"m1":{"command":"demo"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p = make_preset(&conn, "mcp-noop", &[("mcp-m1", "mcp")], &[]);
        let hook_path = mcp_path.clone();
        APPLY_BEFORE_COMMIT_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::write(
                    &hook_path,
                    r#"{"mcpServers":{"m1":{"command":"demo"},"external":{"command":"x"}}}"#,
                )
                .unwrap();
            }));
        });
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(
            res.failures
                .iter()
                .any(|e| e.contains("ANTIGRAVITY_MCP_STALE_REVISION")),
            "{:?}",
            res.failures
        );
        assert!(std::fs::read_to_string(&mcp_path)
            .unwrap()
            .contains("external"));
        assert!(dao::get_base_mcp_conn(&conn, TOOL).unwrap().is_none());
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none());
    }

    #[test]
    fn agy_preset_ma_recovery_cleans_run_dir_from_step_only() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let run_dir = deploy::work_root(home)
            .join("preset-runs")
            .join("step-only");
        std::fs::create_dir_all(&run_dir).unwrap();
        let backup = run_dir.join("mcp-original");
        std::fs::write(&backup, b"x").unwrap();
        let detail = StepDetail {
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            mcp_original_existed: Some(false),
            mcp_original_backup: Some(backup.to_string_lossy().to_string()),
            mcp_original_sha: Some(ag_mcp::sha256_hex(b"x")),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "step-only",
            TOOL,
            1,
            "mcp_create",
            "mcp-x",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        recover_unfinished_preset_engine(home, &conn).unwrap();
        assert!(!run_dir.exists(), "仅步骤记录 run_dir 也必须清理");
        assert!(!deploy::work_root(home).join("preset-runs").exists());
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert_eq!(rows[0].phase, "rolled_back");
    }

    #[test]
    fn agy_preset_b2_rollback_stage_rejects_reassigned_skill_deployment() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        // 用户通过其他入口将同一 Skill 重新部署到了 cliOnly（脱离旧步骤归属）
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::CliOnly, &repo).unwrap();
        let current = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let detail = StepDetail {
            before: None,
            after: None,
            skill_scope: Some("shared".into()),
            skill_target: Some(
                Scope::Shared
                    .dir(home)
                    .join("a")
                    .to_string_lossy()
                    .to_string(),
            ),
            skill_digest: Some(current.deployed_digest.clone()),
            skill_revision: Some(1),
            rollback_stage: Some("removing_current".into()),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "b2-preset",
            TOOL,
            1,
            "deploy",
            "skill-a",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        let err = recover_unfinished_preset_engine(home, &conn).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        let still = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(still.scope, "cliOnly");
        assert!(Scope::CliOnly.dir(home).join("a").is_dir());
    }

    #[test]
    fn agy_preset_b3_cleanup_aborts_before_base_or_created_mcp_base_destroy() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let work = deploy::work_root(home);
        let run_dir = work.join("preset-runs").join("run-b3");
        let backup = work.join("preset-base").join("dep-a");
        let mcp_backup = work.join("preset-base").join("mcp-original");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(run_dir.join("tmp"), b"x").unwrap();
        std::fs::write(backup.join("file"), b"y").unwrap();
        std::fs::write(&mcp_backup, br#"{"mcpServers":{}}"#).unwrap();
        crate::database::dao::base_snapshot::save_base_snapshot_conn(
            &conn,
            TOOL,
            Some("active-preset"),
            &[],
        )
        .unwrap();
        dao::save_base_mcp_conn(
            &conn,
            &dao::BaseMcpRecord {
                tool_id: TOOL.into(),
                backup_path: Some(mcp_backup.to_string_lossy().to_string()),
                original_sha: "orig".into(),
                applied_sha: "orig".into(),
                original_existed: true,
            },
        )
        .unwrap();
        let run_dir_str = run_dir.to_string_lossy().to_string();
        let p = make_preset(
            &conn,
            "b3-clean",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let header_detail = StepDetail {
            run_dir: Some(run_dir_str.clone()),
            mcp_base_created: Some(true),
            mcp_base_backup: Some(mcp_backup.to_string_lossy().to_string()),
            ..Default::default()
        };
        let header_id = log_step(&conn, &p, 0, "run_start", "__run__", &header_detail).unwrap();
        let step_detail = StepDetail {
            run_dir: Some(run_dir_str),
            ..Default::default()
        };
        log_step(&conn, &p, 1, "deploy", "skill-a", &step_detail).unwrap();
        let mut result = crate::services::preset::ApplyResult::default();
        let cleaned = cleanup_failed_apply(
            home,
            &conn,
            header_id,
            &p,
            true,
            true,
            &[(backup.clone(), None), (mcp_backup.clone(), None)],
            &run_dir,
            &[],
            &mut result,
        );
        assert!(!cleaned);
        assert!(!result.conflicts.is_empty());
        assert!(
            crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some(),
            "未收尾步骤存在时不得删除 Skill 基底"
        );
        assert!(
            dao::get_base_mcp_conn(&conn, TOOL).unwrap().is_some(),
            "不得删除 MCP 基底"
        );
        let rows = dao::list_preset_progress_conn(&conn, &p, TOOL).unwrap();
        let header = rows.iter().find(|r| r.action == "run_start").unwrap();
        assert_eq!(header.phase, "prepared", "批次头不得先标记 rolled_back");
        assert!(run_dir.exists() && backup.exists() && mcp_backup.exists());
        // 既有 Skill 基底 + 本批次新增 MCP 基底场景：同样整事务回滚保留
        let p2 = make_preset(
            &conn,
            "b3-clean2",
            &[("skill-b", "skill")],
            &[("skill-b", "shared")],
        );
        let header_id2 = log_step(
            &conn,
            &p2,
            0,
            "run_start",
            "__run__",
            &StepDetail::default(),
        )
        .unwrap();
        log_step(&conn, &p2, 1, "deploy", "skill-b", &StepDetail::default()).unwrap();
        let mut result2 = crate::services::preset::ApplyResult::default();
        let cleaned2 = cleanup_failed_apply(
            home,
            &conn,
            header_id2,
            &p2,
            false,
            true,
            &[(mcp_backup.clone(), None)],
            &run_dir,
            &[],
            &mut result2,
        );
        assert!(!cleaned2);
        assert!(dao::get_base_mcp_conn(&conn, TOOL).unwrap().is_some());
        assert!(mcp_backup.exists());
    }

    #[test]
    fn agy_preset_ma3_capture_base_rejects_external_change_without_residue() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let target = Scope::Shared.dir(home).join("a");
        std::fs::write(target.join("references/probe.txt"), "external").unwrap();
        let err = capture_base_snapshot(home, &conn).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none());
        assert!(!deploy::work_root(home).join("preset-base").exists());
    }

    #[test]
    fn agy_preset_bnew2_missing_target_and_upgraded_repo_rejected_zero_writes() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        std::fs::remove_dir_all(Scope::Shared.dir(home).join("a")).unwrap();
        std::fs::write(repo.join("references/probe.txt"), "A2").unwrap();
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p = make_preset(
            &conn,
            "missing-target",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        let err = apply_preset_engine(home, &conn, &p, false).unwrap_err();
        assert!(err.contains("original version source unavailable"), "{err}");
        assert_eq!(std::fs::read_to_string(&mcp_path).unwrap(), original);
        assert!(dao::list_all_preset_progress_conn(&conn, TOOL)
            .unwrap()
            .is_empty());
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none());
        assert!(!Scope::Shared.dir(home).join("a").exists());
    }

    #[test]
    fn agy_preset_m6_skill_final_state_rechecked_before_commit() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{"native":{"command":"keep"}}}"#).unwrap();
        let p = make_preset(
            &conn,
            "final-state",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        let target = Scope::Shared.dir(home).join("a");
        let hook_target = target.clone();
        APPLY_BEFORE_COMMIT_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::write(hook_target.join("references/probe.txt"), "EXTERNAL").unwrap();
            }));
        });
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(
            res.failures
                .iter()
                .any(|e| e.contains("skill final state mismatch")),
            "{:?}",
            res.failures
        );
        assert_eq!(
            std::fs::read_to_string(target.join("references/probe.txt")).unwrap(),
            "EXTERNAL",
            "外部修改必须保留"
        );
        assert!(!res.conflicts.is_empty() || !res.failures.is_empty());
    }

    #[test]
    fn agy_preset_m6_noop_skill_external_change_rejected_before_commit() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let p = make_preset(
            &conn,
            "noop-final",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let target = Scope::Shared.dir(home).join("a");
        let hook_target = target.clone();
        APPLY_BEFORE_COMMIT_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::write(hook_target.join("references/probe.txt"), "EXTERNAL").unwrap();
            }));
        });
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(
            res.failures
                .iter()
                .any(|e| e.contains("NoOp skill changed before commit")),
            "{:?}",
            res.failures
        );
        assert_eq!(
            std::fs::read_to_string(target.join("references/probe.txt")).unwrap(),
            "EXTERNAL"
        );
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn agy_preset_m4_rollback_dangling_mcp_symlink_not_treated_as_absent() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        symlink(t.path().join("missing-target.json"), &mcp_path).unwrap();
        let detail = StepDetail {
            mcp_original_existed: Some(false),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "mcp-link",
            TOOL,
            1,
            "mcp_create",
            "mcp-x",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        let err = recover_unfinished_preset_engine(home, &conn).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert!(std::fs::symlink_metadata(&mcp_path)
            .unwrap()
            .file_type()
            .is_symlink());
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert_eq!(rows[0].phase, "rollback_failed");
    }

    #[test]
    fn agy_preset_b4_2_restore_rejects_missing_current_target_without_source() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let p_b = make_preset(
            &conn,
            "only-b",
            &[("skill-b", "skill")],
            &[("skill-b", "shared")],
        );
        let res = apply_preset_engine(home, &conn, &p_b, false).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
        // 当前预设在 B；删除 B 目标且仓库升级为 B2
        std::fs::remove_dir_all(Scope::Shared.dir(home).join("b")).unwrap();
        std::fs::write(
            repo_skill_path(home, "b").join("references/probe.txt"),
            "B2",
        )
        .unwrap();
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(
            restored
                .conflicts
                .iter()
                .any(|c| c
                    .contains("current target missing and original version source unavailable")),
            "{:?}",
            restored.conflicts
        );
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some());
        assert!(dao::get_deployment_conn(&conn, "skill-b")
            .unwrap()
            .is_some());
        assert!(
            !Scope::Shared.dir(home).join("a").exists(),
            "冲突必须零写入"
        );
    }

    #[test]
    fn agy_preset_m4_2_migrate_rejects_reoccupied_old_target_before_commit() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let p = make_preset(
            &conn,
            "migrate-check",
            &[("skill-a", "skill")],
            &[("skill-a", "cliOnly")],
        );
        let old_target = Scope::Shared.dir(home).join("a");
        let hook_old = old_target.clone();
        APPLY_BEFORE_COMMIT_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::create_dir_all(&hook_old).unwrap();
                std::fs::write(hook_old.join("SKILL.md"), "external-old-scope").unwrap();
            }));
        });
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(
            res.failures
                .iter()
                .any(|e| e.contains("migrated skill old target reoccupied")),
            "{:?}",
            res.failures
        );
        assert_eq!(
            std::fs::read_to_string(old_target.join("SKILL.md")).unwrap(),
            "external-old-scope"
        );
    }

    #[test]
    fn agy_preset_m4_3_mcp_keep_external_change_blocks_snapshot_destroy() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p = make_preset(
            &conn,
            "mcp-keep-check",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        apply_preset_engine(home, &conn, &p, false).unwrap();
        // 外部把 MCP 改回原始状态：分析为 keep，Skill 也恰好为基底健康态
        std::fs::write(&mcp_path, original).unwrap();
        let hook_path = mcp_path.clone();
        RESTORE_BEFORE_VERIFY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::write(
                    &hook_path,
                    r#"{"mcpServers":{"native":{"command":"keep"},"external":{"command":"x"}}}"#,
                )
                .unwrap();
            }));
        });
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(
            restored
                .conflicts
                .iter()
                .any(|c| c.contains("ANTIGRAVITY_MCP_STALE_REVISION")),
            "{:?}",
            restored.conflicts
        );
        assert!(
            crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some(),
            "MCP 外改时不得销毁基底快照"
        );
        assert!(std::fs::read_to_string(&mcp_path)
            .unwrap()
            .contains("external"));
    }

    #[test]
    fn agy_preset_m5_2_prepared_missing_target_step_rolls_back_to_prestate() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        std::fs::remove_dir_all(Scope::Shared.dir(home).join("a")).unwrap();
        let detail = StepDetail {
            before: Some(rec.clone()),
            skill_scope: Some(rec.scope.clone()),
            skill_target: Some(rec.target_key.clone()),
            skill_digest: Some(rec.deployed_digest.clone()),
            skill_revision: Some(rec.revision + 1),
            skill_expects_absent: Some(false),
            target_missing_before: Some(true),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "m5-2",
            TOOL,
            1,
            "deploy",
            "skill-a",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        recover_unfinished_preset_engine(home, &conn).unwrap();
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert_eq!(rows[0].phase, "rolled_back");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(!Scope::Shared.dir(home).join("a").exists());
    }

    #[test]
    fn agy_preset_b5_1_missing_target_base_backup_survives_repo_overwrite() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        let repo_a = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo_a).unwrap();
        std::fs::remove_dir_all(Scope::Shared.dir(home).join("a")).unwrap();
        let p_b = make_preset(
            &conn,
            "only-b",
            &[("skill-b", "skill")],
            &[("skill-b", "shared")],
        );
        let res = apply_preset_engine(home, &conn, &p_b, false).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
        let base = dao::list_base_deployments_conn(&conn).unwrap();
        let base_a = base.iter().find(|b| b.extension_id == "skill-a").unwrap();
        assert!(
            base_a.backup_path.is_some(),
            "目标缺失的基底必须从仓库制作独立备份"
        );
        // 覆盖安装仓库 A2 后恢复默认仍应恢复 A1
        std::fs::write(repo_a.join("references/probe.txt"), "A2").unwrap();
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
        assert_eq!(
            std::fs::read_to_string(Scope::Shared.dir(home).join("a/references/probe.txt"))
                .unwrap(),
            "A1"
        );
        assert!(!Scope::Shared.dir(home).join("b").exists());
    }

    #[test]
    fn agy_preset_m7_2_missing_target_redeploy_failure_restores_ledger_without_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let before = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        std::fs::remove_dir_all(Scope::Shared.dir(home).join("a")).unwrap();
        let p = make_preset(
            &conn,
            "redeploy-fail",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        let res = apply_preset_engine_inner(home, &conn, &p, false, None, &|_, _, _| {
            Err("ANTIGRAVITY_MCP_WRITE_FAIL: simulated failure".into())
        })
        .unwrap();
        assert!(!res.failures.is_empty());
        let restored = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(restored.scope, before.scope);
        assert_eq!(restored.target_key, before.target_key);
        assert_eq!(restored.deployed_digest, before.deployed_digest);
        assert_eq!(restored.revision, before.revision);
        assert!(
            !Scope::Shared.dir(home).join("a").exists(),
            "回滚必须恢复“账本存在但目标缺失”的前态，不得重新创建目标"
        );
        let (enabled, status): (i64, String) = conn
            .query_row(
                "SELECT enabled, link_status FROM extension_assignments
                 WHERE extension_id = 'skill-a' AND agent_tool_id = 'antigravity'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(enabled, 1);
        assert_eq!(status, "managed");
        assert_eq!(std::fs::read_to_string(&mcp_path).unwrap(), original);
    }

    #[test]
    fn agy_preset_b30_1_rollback_stops_earlier_steps_for_same_skill_after_failure() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::CliOnly, &repo).unwrap();
        let cur = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let backup_dir = deploy::work_root(home)
            .join("preset-runs")
            .join("b30")
            .join("old-cli");
        std::fs::create_dir_all(backup_dir.parent().unwrap()).unwrap();
        package::copy_package(Path::new(&cur.target_key), &backup_dir).unwrap();
        // restore_disable 已执行：当前记录/目标缺失，日志为 applied
        deploy::undeploy_skill(home, &conn, "skill-a").unwrap();
        let shared_target = Scope::Shared.dir(home).join("a");
        let shared_digest = package::digest_package(&repo).unwrap();
        let step1 = StepDetail {
            before: Some(cur.clone()),
            backup: Some(backup_dir.to_string_lossy().to_string()),
            skill_scope: Some("cliOnly".into()),
            skill_target: Some(cur.target_key.clone()),
            skill_digest: Some(cur.deployed_digest.clone()),
            skill_expects_absent: Some(true),
            target_missing_before: Some(false),
            ..Default::default()
        };
        let step2 = StepDetail {
            before: None,
            skill_scope: Some("shared".into()),
            skill_target: Some(shared_target.to_string_lossy().to_string()),
            skill_digest: Some(shared_digest.clone()),
            skill_revision: Some(1),
            skill_expects_absent: Some(false),
            target_missing_before: Some(false),
            ..Default::default()
        };
        let pid1 = dao::add_preset_progress_conn(
            &conn,
            "__restore__",
            TOOL,
            1,
            "restore_disable",
            "skill-a",
            "applied",
            &serde_json::to_string(&step1).unwrap(),
        )
        .unwrap();
        let pid2 = dao::add_preset_progress_conn(
            &conn,
            "__restore__",
            TOOL,
            2,
            "restore_deploy",
            "skill-a",
            "applied",
            &serde_json::to_string(&step2).unwrap(),
        )
        .unwrap();
        // Shared 目标被外部占用，restore_deploy 回滚失败
        std::fs::create_dir_all(shared_target.parent().unwrap()).unwrap();
        package::copy_package(&repo, &shared_target).unwrap();
        let err = recover_unfinished_preset_engine(home, &conn).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        let r1 = rows.iter().find(|r| r.id == pid1).unwrap();
        let r2 = rows.iter().find(|r| r.id == pid2).unwrap();
        assert_eq!(r2.phase, "rollback_failed");
        assert_eq!(
            r1.phase, "applied",
            "同一技能较晚步骤失败后不得提前回滚更早步骤"
        );
        // 清除外部占用后重试：应按逆序完成两步恢复
        std::fs::remove_dir_all(&shared_target).unwrap();
        recover_unfinished_preset_engine(home, &conn).unwrap();
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert!(rows.iter().all(|r| r.phase == "rolled_back"), "{rows:?}");
        let restored = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        assert_eq!(restored.scope, "cliOnly");
        assert_eq!(restored.deployed_digest, cur.deployed_digest);
        assert_eq!(
            std::fs::read_to_string(Scope::CliOnly.dir(home).join("a/references/probe.txt"))
                .unwrap(),
            "A1"
        );
    }

    #[test]
    fn agy_preset_b31_1_missing_target_disable_step_rejects_reappeared_external_target() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let rec = dao::get_deployment_conn(&conn, "skill-a").unwrap().unwrap();
        let target = Scope::Shared.dir(home).join("a");
        std::fs::remove_dir_all(&target).unwrap();
        let detail = StepDetail {
            before: Some(rec.clone()),
            skill_scope: Some(rec.scope.clone()),
            skill_target: Some(rec.target_key.clone()),
            skill_digest: Some(rec.deployed_digest.clone()),
            skill_expects_absent: Some(true),
            target_missing_before: Some(true),
            ..Default::default()
        };
        let pid = dao::add_preset_progress_conn(
            &conn,
            "__restore__",
            TOOL,
            1,
            "disable",
            "skill-a",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        // 预先撤销成功后的状态？此处模拟停用步骤 prepared 后外部重新放入同摘要目标
        package::copy_package(&repo, &target).unwrap();
        let err = recover_unfinished_preset_engine(home, &conn).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert!(target.is_dir(), "外部重新出现的同摘要目标必须保留");
        let row = dao::list_all_preset_progress_conn(&conn, TOOL)
            .unwrap()
            .into_iter()
            .find(|r| r.id == pid)
            .unwrap();
        assert_eq!(row.phase, "rollback_failed");
        // 清除外部占位后再次恢复：应按原前态完成回滚（账本保留、目标仍缺失）
        std::fs::remove_dir_all(&target).unwrap();
        recover_unfinished_preset_engine(home, &conn).unwrap();
        let row = dao::list_all_preset_progress_conn(&conn, TOOL)
            .unwrap()
            .into_iter()
            .find(|r| r.id == pid)
            .unwrap();
        assert_eq!(row.phase, "rolled_back");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(!target.exists());
    }

    #[test]
    fn agy_preset_b32_1_apply_disable_rejects_target_reappeared_after_prestate_probe() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let target = Scope::Shared.dir(home).join("a");
        std::fs::remove_dir_all(&target).unwrap();
        let hook_target = target.clone();
        let hook_repo = repo.clone();
        PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |_| {
                package::copy_package(&hook_repo, &hook_target).unwrap();
            }));
        });
        let p = make_preset(&conn, "empty-disable", &[], &[]);
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            res.conflicts.iter().any(|c| c.contains("reappeared")),
            "{:?}",
            res.conflicts
        );
        assert!(target.is_dir(), "外部同摘要目标必须保留");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
    }

    #[test]
    fn agy_preset_b32_1_restore_disable_rejects_target_reappeared_after_prestate_probe() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        crate::database::dao::base_snapshot::save_base_snapshot_conn(
            &conn,
            TOOL,
            Some("base-empty"),
            &[],
        )
        .unwrap();
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let target = Scope::Shared.dir(home).join("a");
        std::fs::remove_dir_all(&target).unwrap();
        let hook_target = target.clone();
        let hook_repo = repo.clone();
        PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |_| {
                package::copy_package(&hook_repo, &hook_target).unwrap();
            }));
        });
        let res = restore_preset_engine(home, &conn, false).unwrap();
        PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            res.conflicts.iter().any(|c| c.contains("reappeared")),
            "{:?}",
            res.conflicts
        );
        assert!(target.is_dir(), "外部同摘要目标必须保留");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some());
    }

    #[test]
    fn agy_preset_b3_preview_revision_binds_apply_state_changes() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        make_skill(home, "c", "C1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{"native":{"command":"keep"}}}"#).unwrap();
        let p = make_preset(
            &conn,
            "p-bind",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        let rev = compute_apply_plan_revision(home, &conn, &p).unwrap();
        // 预览后新增部署 C → 旧修订拒绝且零写入
        let repo_c = repo_skill_path(home, "c");
        deploy::deploy_skill_engine(home, &conn, "skill-c", "c", Scope::CliOnly, &repo_c).unwrap();
        let before_mcp = std::fs::read(&mcp_path).unwrap();
        let err = apply_preset_engine_expected(home, &conn, &p, false, Some(&rev)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_STALE"), "{err}");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        assert_eq!(std::fs::read(&mcp_path).unwrap(), before_mcp);
        // 新修订后修改预设作用域 → 旧修订继续拒绝
        let rev2 = compute_apply_plan_revision(home, &conn, &p).unwrap();
        dao::set_preset_scope_conn(&conn, &p, "skill-a", "cliOnly").unwrap();
        let err = apply_preset_engine_expected(home, &conn, &p, false, Some(&rev2)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_STALE"), "{err}");
        // 新修订后更新仓库源摘要 → 旧修订拒绝
        let rev3 = compute_apply_plan_revision(home, &conn, &p).unwrap();
        std::fs::write(
            repo_skill_path(home, "a").join("references/probe.txt"),
            "A2",
        )
        .unwrap();
        let err = apply_preset_engine_expected(home, &conn, &p, false, Some(&rev3)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_STALE"), "{err}");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        // 新修订后外部修改 MCP 文件 → 零写入拒绝
        let rev4 = compute_apply_plan_revision(home, &conn, &p).unwrap();
        std::fs::write(
            &mcp_path,
            r#"{"mcpServers":{"native":{"command":"keep"},"x":{"command":"y"}}}"#,
        )
        .unwrap();
        let before_mcp = std::fs::read(&mcp_path).unwrap();
        let err = apply_preset_engine_expected(home, &conn, &p, false, Some(&rev4)).unwrap_err();
        assert!(
            err.contains("ANTIGRAVITY_PREVIEW_STALE") || err.contains("STALE_REVISION"),
            "{err}"
        );
        assert_eq!(std::fs::read(&mcp_path).unwrap(), before_mcp);
        // 当前修订可正常执行
        let good_rev = compute_apply_plan_revision(home, &conn, &p).unwrap();
        let res = apply_preset_engine_expected(home, &conn, &p, false, Some(&good_rev)).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
    }

    #[test]
    fn agy_preset_b3_restore_preview_revision_binds_restore_state() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        crate::database::dao::base_snapshot::save_base_snapshot_conn(
            &conn,
            TOOL,
            Some("p-active"),
            &[],
        )
        .unwrap();
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let preview = preview_restore_engine(home, &conn).unwrap();
        let rev = preview.preview_revision.clone().expect("preview revision");
        // 预览后切换激活预设 → 旧修订零写入拒绝
        conn.execute(
            "UPDATE tool_base_snapshots SET active_preset_id = 'p-other' WHERE tool_id = ?1",
            [TOOL],
        )
        .unwrap();
        let err = restore_preset_engine_expected(home, &conn, false, Some(&rev)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_STALE"), "{err}");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(Scope::Shared.dir(home).join("a").is_dir());
        // 刷新预览修订后可恢复
        let fresh = preview_restore_engine(home, &conn)
            .unwrap()
            .preview_revision
            .unwrap();
        let res = restore_preset_engine_expected(home, &conn, false, Some(&fresh)).unwrap();
        assert!(res.conflicts.is_empty(), "{:?}", res.conflicts);
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
    }

    #[test]
    fn agy_preset_m2_switch_exits_old_taken_over_mcp_items() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m2.json"), r#"{"command":"demo2"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"native":{"command":"keep"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let p_a = make_preset(&conn, "a-mcp", &[("mcp-m1", "mcp")], &[]);
        let p_b = make_preset(
            &conn,
            "b-skill",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        apply_preset_engine(home, &conn, &p_a, false).unwrap();
        let after_a = std::fs::read_to_string(&mcp_path).unwrap();
        assert!(after_a.contains("\"m1\""));
        let res_b = apply_preset_engine(home, &conn, &p_b, false).unwrap();
        assert!(res_b.failures.is_empty(), "{:?}", res_b.failures);
        let after_b_value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        let original_value: serde_json::Value = serde_json::from_str(original).unwrap();
        assert_eq!(
            after_b_value, original_value,
            "切换后旧预设创建的 MCP 必须退出"
        );
        assert!(dao::get_preset_mcp_ownership_conn(&conn, TOOL)
            .unwrap()
            .is_empty());
        // A 启用原禁用 m1 → B 使用 m2：退出恢复禁用，恢复默认回到原始字节
        let original2 = r#"{"mcpServers":{"native":{"command":"keep"},"m1":{"command":"demo","disabled":true}}}"#;
        let p_restore = restore_preset_engine(home, &conn, false).unwrap();
        assert!(p_restore.conflicts.is_empty(), "{:?}", p_restore.conflicts);
        std::fs::write(&mcp_path, original2).unwrap();
        let p_a2 = make_preset(&conn, "a-enable", &[("mcp-m1", "mcp")], &[]);
        let p_b2 = make_preset(&conn, "b-m2", &[("mcp-m2", "mcp")], &[]);
        apply_preset_engine(home, &conn, &p_a2, false).unwrap();
        let after_enable: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert!(after_enable["mcpServers"]["m1"].get("disabled").is_none());
        let res_b2 = apply_preset_engine(home, &conn, &p_b2, false).unwrap();
        assert!(res_b2.failures.is_empty(), "{:?}", res_b2.failures);
        let after_b2: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert_eq!(
            after_b2["mcpServers"]["m1"]["disabled"], true,
            "旧预设启用的项切换后恢复原禁用"
        );
        assert!(after_b2["mcpServers"].get("m2").is_some());
        assert_eq!(after_b2["mcpServers"]["native"]["command"], "keep");
        // A/B 共同包含 m1 时所有权转移，后续切入 C 才退出
        let r = restore_preset_engine(home, &conn, false).unwrap();
        assert!(r.conflicts.is_empty(), "{:?}", r.conflicts);
        std::fs::write(&mcp_path, original).unwrap();
        let p_a = make_preset(&conn, "a-m1", &[("mcp-m1", "mcp")], &[]);
        let p_b_both = make_preset(&conn, "b-both", &[("mcp-m1", "mcp")], &[]);
        let p_c = make_preset(
            &conn,
            "c-none",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let res_a: crate::services::preset::ApplyResult =
            apply_preset_engine(home, &conn, &p_a, false).unwrap();
        assert!(
            res_a.cleanup_warnings.is_empty(),
            "{:?}",
            res_a.cleanup_warnings
        );
        let res_b_both = apply_preset_engine(home, &conn, &p_b_both, false).unwrap();
        assert!(res_b_both.failures.is_empty(), "{:?}", res_b_both.failures);
        assert!(
            res_b_both.cleanup_warnings.is_empty(),
            "全 NoOp MCP 切换不得留下运行备份或清理告警: {:?}",
            res_b_both.cleanup_warnings
        );
        assert!(!deploy::work_root(home).join("preset-runs").exists());
        assert_eq!(
            dao::get_preset_mcp_ownership_conn(&conn, TOOL).unwrap(),
            vec!["m1".to_string()]
        );
        let res_c = apply_preset_engine(home, &conn, &p_c, false).unwrap();
        assert!(
            res_c.removed.iter().any(|id| id == "mcp-m1"),
            "退出旧接管新建 MCP 项应计入 removed: {:?}",
            res_c.removed
        );
        assert!(
            !res_c.disabled.iter().any(|id| id == "mcp-m1"),
            "移除的 MCP 项不应混入 disabled: {:?}",
            res_c.disabled
        );
        let after_c_value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert_eq!(after_c_value, original_value);
        // 切换中途失败：回滚恢复切换前 MCP 且保留旧所有权
        let p_fail = make_preset(
            &conn,
            "fail-switch",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        apply_preset_engine(home, &conn, &p_a, false).unwrap();
        let before_switch = std::fs::read_to_string(&mcp_path).unwrap();
        let res = apply_preset_engine_inner(home, &conn, &p_fail, false, None, &|path, rev, op| {
            ag_mcp::write_config(path, rev, op)?;
            Err("ANTIGRAVITY_MCP_WRITE_TMP: simulated switch failure after exit side effect".into())
        })
        .unwrap();
        assert!(!res.failures.is_empty());
        assert_eq!(std::fs::read_to_string(&mcp_path).unwrap(), before_switch);
        assert_eq!(
            dao::get_preset_mcp_ownership_conn(&conn, TOOL).unwrap(),
            vec!["m1".to_string()]
        );
    }

    #[test]
    fn agy_preset_m3_restore_preserves_untracked_run_and_base_entries() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        let repo_b = repo_skill_path(home, "b");
        deploy::deploy_skill_engine(home, &conn, "skill-b", "b", Scope::Shared, &repo_b).unwrap();
        let p = make_preset(
            &conn,
            "restore-clean",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        apply_preset_engine(home, &conn, &p, false).unwrap();
        let base_root = deploy::work_root(home).join("preset-base");
        let foreign_base = base_root.join("other-batch");
        std::fs::create_dir_all(&foreign_base).unwrap();
        std::fs::write(foreign_base.join("keep.txt"), b"foreign").unwrap();
        let work = deploy::work_root(home);
        let hook_work = work.clone();
        RESTORE_BEFORE_VERIFY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                let runs = hook_work.join("restore-runs");
                let entry = std::fs::read_dir(&runs).unwrap().next().unwrap().unwrap();
                std::fs::write(entry.path().join("foreign.txt"), b"foreign").unwrap();
            }));
        });
        let res = restore_preset_engine(home, &conn, false).unwrap();
        assert!(res.conflicts.is_empty(), "{:?}", res.conflicts);
        assert!(
            res.cleanup_warnings
                .iter()
                .any(|w| w.contains("untracked content preserved")),
            "{:?}",
            res.cleanup_warnings
        );
        assert_eq!(
            std::fs::read(foreign_base.join("keep.txt")).unwrap(),
            b"foreign"
        );
        let runs = work.join("restore-runs");
        let run_entry = std::fs::read_dir(&runs).unwrap().next().unwrap().unwrap();
        assert_eq!(
            std::fs::read(run_entry.path().join("foreign.txt")).unwrap(),
            b"foreign"
        );
        assert!(!run_entry.path().join("mcp-before-restore").exists());
        assert!(Scope::Shared.dir(home).join("b").is_dir());
    }

    #[test]
    fn agy_preset_m3_recovery_preserves_untracked_run_content() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        let run_dir = deploy::work_root(home)
            .join("preset-runs")
            .join("run-foreign");
        std::fs::create_dir_all(&run_dir).unwrap();
        let backup = run_dir.join("mcp-original");
        std::fs::write(&backup, b"tracked").unwrap();
        std::fs::write(run_dir.join("foreign.txt"), b"keep").unwrap();
        let detail = StepDetail {
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            mcp_original_backup: Some(backup.to_string_lossy().to_string()),
            mcp_original_sha: Some(ag_mcp::sha256_hex(b"tracked")),
            ..Default::default()
        };
        dao::add_preset_progress_conn(
            &conn,
            "run-foreign",
            TOOL,
            0,
            "run_start",
            "__run__",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        let err = recover_unfinished_preset_engine(home, &conn).unwrap_err();
        assert!(err.contains("untracked content preserved"), "{err}");
        assert!(!backup.exists(), "已验证的本批次备份应清理");
        assert_eq!(std::fs::read(run_dir.join("foreign.txt")).unwrap(), b"keep");
    }

    #[test]
    fn agy_preset_b1_b3_disable_target_state_bound_into_preview_revision() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let target = Scope::Shared.dir(home).join("a");
        let p = make_preset(&conn, "empty-b1", &[], &[]);
        // 预览时缺失 → 同摘要重现：必须判过期，外部目录/账本/进度零变化
        std::fs::remove_dir_all(&target).unwrap();
        let rev_missing = compute_apply_plan_revision(home, &conn, &p).unwrap();
        package::copy_package(&repo, &target).unwrap();
        let err =
            apply_preset_engine_expected(home, &conn, &p, false, Some(&rev_missing)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_STALE"), "{err}");
        assert!(target.is_dir(), "预览后重现的外部同摘要目标必须保留");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(dao::list_all_preset_progress_conn(&conn, TOOL)
            .unwrap()
            .is_empty());
        // 预览时存在 → 变缺失：反向亦判过期且零写入
        let rev_present = compute_apply_plan_revision(home, &conn, &p).unwrap();
        std::fs::remove_dir_all(&target).unwrap();
        let err =
            apply_preset_engine_expected(home, &conn, &p, false, Some(&rev_present)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_STALE"), "{err}");
        assert!(!target.exists());
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(dao::list_all_preset_progress_conn(&conn, TOOL)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn agy_preset_b3_capture_base_failure_preserves_unverified_and_untracked() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-b",
            "b",
            Scope::Shared,
            &repo_skill_path(home, "b"),
        )
        .unwrap();
        let target_b = Scope::Shared.dir(home).join("b");
        let hook_target_b = target_b.clone();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(0usize));
        let hook_calls = calls.clone();
        CAPTURE_AFTER_COPY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |dest: &Path| {
                let mut n = hook_calls.borrow_mut();
                *n += 1;
                if *n == 1 {
                    let base_dir = dest.parent().unwrap();
                    std::fs::write(base_dir.join("foreign.txt"), b"keep").unwrap();
                    std::fs::write(&hook_target_b.join("references/probe.txt"), "EXTERNAL")
                        .unwrap();
                }
            }));
        });
        let err = capture_base_snapshot(home, &conn).unwrap_err();
        CAPTURE_AFTER_COPY_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(err.contains("untracked content preserved"), "{err}");
        let base_root = deploy::work_root(home).join("preset-base");
        let dirs: Vec<PathBuf> = std::fs::read_dir(&base_root)
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(dirs.len(), 1, "批次目录必须保留未跟踪现场");
        assert_eq!(std::fs::read(dirs[0].join("foreign.txt")).unwrap(), b"keep");
        assert!(
            !dirs[0].read_dir().unwrap().any(|e| {
                let p = e.unwrap().path();
                p.is_dir()
            }),
            "已验证的本批次备份应清理，未核实内容保留"
        );
        assert_eq!(
            std::fs::read_to_string(target_b.join("references/probe.txt")).unwrap(),
            "EXTERNAL"
        );
    }

    #[test]
    fn agy_preset_b3_capture_base_db_failure_preserves_untracked_only() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        deploy::deploy_skill_engine(
            home,
            &conn,
            "skill-a",
            "a",
            Scope::Shared,
            &repo_skill_path(home, "a"),
        )
        .unwrap();
        conn.execute(
            "CREATE TRIGGER fail_base_snap BEFORE INSERT ON tool_base_snapshots
             BEGIN SELECT RAISE(FAIL, 'simulated snapshot commit failure'); END;",
            [],
        )
        .unwrap();
        CAPTURE_AFTER_COPY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |dest: &Path| {
                std::fs::write(dest.parent().unwrap().join("foreign.txt"), b"keep").unwrap();
            }));
        });
        let err = capture_base_snapshot(home, &conn).unwrap_err();
        CAPTURE_AFTER_COPY_HOOK.with(|h| *h.borrow_mut() = None);
        conn.execute("DROP TRIGGER fail_base_snap", []).unwrap();
        assert!(err.contains("untracked content preserved"), "{err}");
        let base_root = deploy::work_root(home).join("preset-base");
        let dirs: Vec<PathBuf> = std::fs::read_dir(&base_root)
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(dirs.len(), 1);
        assert_eq!(std::fs::read(dirs[0].join("foreign.txt")).unwrap(), b"keep");
        assert_eq!(
            std::fs::read_dir(&dirs[0])
                .unwrap()
                .filter(|e| e.as_ref().unwrap().path().is_dir())
                .count(),
            0,
            "已验证备份必须清理"
        );
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_none());
    }

    #[test]
    fn agy_preset_m2_unfinished_rejects_preview_and_bound_apply_restore() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let p = make_preset(
            &conn,
            "pending-check",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let detail = StepDetail::default();
        dao::add_preset_progress_conn(
            &conn,
            "other-pending",
            TOOL,
            1,
            "deploy",
            "skill-a",
            "prepared",
            &serde_json::to_string(&detail).unwrap(),
        )
        .unwrap();
        let err = preview_apply_engine(home, &conn, &p).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        let err = apply_preset_engine_expected(home, &conn, &p, false, Some("stale")).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        let err = preview_restore_engine(home, &conn).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        let err = restore_preset_engine_expected(home, &conn, false, Some("stale")).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        // 正式平台门开启时未完成批次仍统一返回待恢复，而不是 mac 写入关闭
        let err = apply_preset_engine_expected(home, &conn, &p, true, Some("stale")).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        let err = restore_preset_engine_expected(home, &conn, true, Some("stale")).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_none());
        assert!(!Scope::Shared.dir(home).join("a").exists());
        let rows = dao::list_all_preset_progress_conn(&conn, TOOL).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].phase, "prepared",
            "被拒绝的预览/确认不得触发恢复写入"
        );
    }

    #[test]
    fn agy_preset_m4_base_mcp_backup_uses_unique_slot_preserving_residue() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let original = r#"{"mcpServers":{"m1":{"command":"demo"}}}"#;
        std::fs::write(&mcp_path, original).unwrap();
        let old_residue = deploy::work_root(home)
            .join("preset-base")
            .join("mcp-original");
        std::fs::create_dir_all(old_residue.parent().unwrap()).unwrap();
        std::fs::write(&old_residue, b"old-scene").unwrap();
        let p = make_preset(&conn, "same-mcp", &[("mcp-m1", "mcp")], &[]);
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(res.failures.is_empty(), "{:?}", res.failures);
        assert_eq!(std::fs::read(&old_residue).unwrap(), b"old-scene");
        let base_mcp = dao::get_base_mcp_conn(&conn, TOOL).unwrap().unwrap();
        let backup = PathBuf::from(base_mcp.backup_path.unwrap());
        assert_ne!(backup, old_residue);
        assert!(backup.is_file());
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(restored.conflicts.is_empty(), "{:?}", restored.conflicts);
        assert_eq!(
            std::fs::read(&old_residue).unwrap(),
            b"old-scene",
            "旧现场不得被覆盖或清理"
        );
        assert!(!backup.exists(), "本批次唯一备份应清理");
        assert!(
            restored
                .cleanup_warnings
                .iter()
                .any(|w| w.contains("untracked content preserved")),
            "{:?}",
            restored.cleanup_warnings
        );
    }

    #[test]
    fn agy_preset_m1_production_entry_requires_preview_revision() {
        let err = apply_antigravity_preset_with_revision("p", None).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_REQUIRED"), "{err}");
        let err = restore_antigravity_with_revision(None).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_REQUIRED"), "{err}");
        let err = crate::services::preset::deactivate_preset("p", "antigravity").unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PREVIEW_REQUIRED"), "{err}");
    }

    #[test]
    fn agy_preset_m1_r1_present_target_disappearing_after_backup_conflicts() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let target = Scope::Shared.dir(home).join("a");
        let hook_target = target.clone();
        PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |_| {
                std::fs::remove_dir_all(&hook_target).unwrap();
            }));
        });
        let p = make_preset(&conn, "present-disappear", &[], &[]);
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            res.failures
                .iter()
                .any(|e| e.contains("planned target disappeared")),
            "{:?}",
            res.failures
        );
        assert!(!target.exists(), "不得回滚重建用户已删除的目录");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
    }

    #[test]
    fn agy_preset_m1_r1_restore_present_target_disappearing_after_backup_conflicts() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let repo = repo_skill_path(home, "a");
        crate::database::dao::base_snapshot::save_base_snapshot_conn(
            &conn,
            TOOL,
            Some("base-empty"),
            &[],
        )
        .unwrap();
        deploy::deploy_skill_engine(home, &conn, "skill-a", "a", Scope::Shared, &repo).unwrap();
        let target = Scope::Shared.dir(home).join("a");
        let hook_target = target.clone();
        PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |_| {
                std::fs::remove_dir_all(&hook_target).unwrap();
            }));
        });
        let res = restore_preset_engine(home, &conn, false).unwrap();
        PRESET_BEFORE_DISABLE_UNDEPLOY_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            res.conflicts
                .iter()
                .any(|e| e.contains("planned target disappeared")),
            "{:?}",
            res.conflicts
        );
        assert!(!target.exists(), "不得凭备份重建用户已删除的目录");
        assert!(dao::get_deployment_conn(&conn, "skill-a")
            .unwrap()
            .is_some());
        assert!(crate::database::dao::base_snapshot::get_base_snapshot_conn(&conn, TOOL).is_some());
    }

    #[test]
    fn agy_preset_m2_r1_base_mcp_backup_slot_race_never_overwrites() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{}}"#).unwrap();
        let p = make_preset(&conn, "slot-race", &[("mcp-m1", "mcp")], &[]);
        BEFORE_BASE_MCP_BACKUP_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |slot: &Path| {
                if let Some(parent) = slot.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(slot, b"race-scene").unwrap();
            }));
        });
        let err = apply_preset_engine(home, &conn, &p, false).unwrap_err();
        BEFORE_BASE_MCP_BACKUP_HOOK.with(|h| *h.borrow_mut() = None);
        assert!(
            err.contains("ANTIGRAVITY_MCP_STALE_REVISION") || err.contains("exists or is unsafe"),
            "{err}"
        );
        let base_root = deploy::work_root(home).join("preset-base");
        let entries: Vec<PathBuf> = std::fs::read_dir(&base_root)
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .collect();
        assert_eq!(entries.len(), 1, "并发出现现场必须保留");
        assert_eq!(std::fs::read(&entries[0]).unwrap(), b"race-scene");
        assert!(dao::get_base_mcp_conn(&conn, TOOL).unwrap().is_none());
    }

    #[test]
    fn agy_preset_f3_mixed_skill_failure_cleans_mcp_original_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{}}"#).unwrap();
        let p = make_preset(
            &conn,
            "mix-f3",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        let probe = home.join(".tuvis/skills/a/references/probe.txt");
        deploy::set_before_stage_copy_hook_for_test(move || {
            std::fs::write(&probe, "MUTATED").unwrap();
        });
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert!(!res.failures.is_empty(), "{res:?}");
        assert!(
            res.conflicts.is_empty(),
            "不应产生未追踪残余冲突: {:?}",
            res.conflicts
        );
        let runs_dir = deploy::work_root(home).join("preset-runs");
        let remaining: Vec<_> = std::fs::read_dir(&runs_dir)
            .map(|r| r.flatten().collect())
            .unwrap_or_default();
        assert!(
            remaining.is_empty(),
            "mcp-original 备份应已核实清理: {remaining:?}"
        );
        assert!(!has_unfinished_preset_step(&conn).unwrap());
    }

    #[test]
    fn agy_preset_f4_pure_skill_restore_ignores_corrupted_mcp_file() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        let p = make_preset(
            &conn,
            "skill-only-f4",
            &[("skill-a", "skill")],
            &[("skill-a", "shared")],
        );
        let res = apply_preset_engine(home, &conn, &p, false).unwrap();
        assert_eq!(res.success, 1);

        // 让 MCP 配置路径处于异常不可读状态（例如目录占位而非普通文件）
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(&mcp_path).unwrap();

        let preview = preview_restore_engine(home, &conn).unwrap();
        assert!(preview.preview_revision.is_some());
        let restored = restore_preset_engine(home, &conn, false).unwrap();
        assert!(restored.conflicts.is_empty(), "{restored:?}");
        assert!(restored.cleanup_warnings.is_empty(), "{restored:?}");
        assert!(!Scope::Shared.dir(home).join("a").exists());
        assert!(mcp_path.is_dir());
    }

    #[test]
    fn agy_preset_f3_startup_recovery_cleans_mcp_original_backup() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{}}"#).unwrap();
        let p = make_preset(
            &conn,
            "mix-f3-boot",
            &[("skill-a", "skill"), ("mcp-m1", "mcp")],
            &[("skill-a", "shared")],
        );
        let run_dir = deploy::work_root(home).join("preset-runs/boot-run");
        std::fs::create_dir_all(&run_dir).unwrap();
        let mcp_backup = run_dir.join("mcp-original");
        let sha = ag_mcp::snapshot_to_backup(&mcp_path, &mcp_backup)
            .unwrap()
            .unwrap();
        let detail = StepDetail {
            run_dir: Some(run_dir.to_string_lossy().to_string()),
            mcp_original_backup: Some(mcp_backup.to_string_lossy().to_string()),
            mcp_original_existed: Some(true),
            mcp_original_sha: Some(sha),
            ..Default::default()
        };
        log_step(&conn, &p, 0, "run_start", "__run__", &detail).unwrap();
        let msgs = recover_unfinished_preset_engine(home, &conn).unwrap();
        assert!(!msgs.is_empty());
        assert!(
            !mcp_backup.exists(),
            "启动恢复应清理已核实归属的 mcp-original"
        );
        assert!(!run_dir.exists(), "run_dir 应清理干净");
    }

    #[test]
    fn agy_preset_f7_preview_includes_scope_changes_and_affected_hosts() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        make_skill(home, "a", "A1");
        make_skill(home, "b", "B1");
        make_skill(home, "c", "C1");
        // 1) 应用预设1：a=shared, b=cliOnly
        let p1 = make_preset(
            &conn,
            "p1-f7",
            &[("skill-a", "skill"), ("skill-b", "skill")],
            &[("skill-a", "shared"), ("skill-b", "cliOnly")],
        );
        let prev1 = preview_apply_engine(home, &conn, &p1).unwrap();
        assert_eq!(prev1.antigravity_scope_changes.len(), 2);
        let ca = prev1
            .antigravity_scope_changes
            .iter()
            .find(|c| c.extension_id == "skill-a")
            .unwrap();
        assert_eq!(ca.action, "deploy");
        assert_eq!(ca.current_scope, None);
        assert_eq!(ca.target_scope.as_deref(), Some("shared"));
        assert_eq!(ca.affected_hosts, "app_and_cli");
        apply_preset_engine(home, &conn, &p1, false).unwrap();

        // 2) 切换到预设2：a 迁移 shared->cliOnly, b 迁移 cliOnly->shared, c 新增 shared
        let p2 = make_preset(
            &conn,
            "p2-f7",
            &[
                ("skill-a", "skill"),
                ("skill-b", "skill"),
                ("skill-c", "skill"),
            ],
            &[
                ("skill-a", "cliOnly"),
                ("skill-b", "shared"),
                ("skill-c", "shared"),
            ],
        );
        let prev2 = preview_apply_engine(home, &conn, &p2).unwrap();
        let ma = prev2
            .antigravity_scope_changes
            .iter()
            .find(|c| c.extension_id == "skill-a")
            .unwrap();
        assert_eq!(ma.action, "migrate");
        assert_eq!(ma.current_scope.as_deref(), Some("shared"));
        assert_eq!(ma.target_scope.as_deref(), Some("cliOnly"));
        assert_eq!(ma.affected_hosts, "app_and_cli");

        let mb = prev2
            .antigravity_scope_changes
            .iter()
            .find(|c| c.extension_id == "skill-b")
            .unwrap();
        assert_eq!(mb.action, "migrate");
        assert_eq!(mb.current_scope.as_deref(), Some("cliOnly"));
        assert_eq!(mb.target_scope.as_deref(), Some("shared"));
        assert_eq!(mb.affected_hosts, "app_and_cli");
        apply_preset_engine(home, &conn, &p2, false).unwrap();

        // 3) 切换到预设3：仅保留 a (cliOnly)，停用共享项 b、c
        let p3 = make_preset(
            &conn,
            "p3-f7",
            &[("skill-a", "skill")],
            &[("skill-a", "cliOnly")],
        );
        let prev3 = preview_apply_engine(home, &conn, &p3).unwrap();
        let db = prev3
            .antigravity_scope_changes
            .iter()
            .find(|c| c.extension_id == "skill-b")
            .unwrap();
        assert_eq!(db.action, "disable");
        assert!(db.current_scope.as_deref() == Some("shared"));
        assert_eq!(db.target_scope, None);
        assert_eq!(db.affected_hosts, "app_and_cli");
    }

    #[test]
    fn agy_r3_g06_mcp_snapshot_changes_leave_no_backup_residue() {
        fn find_mcp_original(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if entry.file_name() == "mcp-original" {
                    out.push(p);
                } else if p.is_dir() {
                    find_mcp_original(&p, out);
                }
            }
        }
        let work_runs = |home: &Path| -> Vec<PathBuf> {
            let mut out = Vec::new();
            find_mcp_original(&deploy::work_root(home).join("preset-runs"), &mut out);
            out
        };

        // 1) A -> B（备份读取前外部改写）
        {
            let t = tempfile::tempdir().unwrap();
            let home = t.path();
            let conn = mem();
            std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
            std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
            let mcp_path = ag_mcp::config_path(home);
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(&mcp_path, r#"{"mcpServers":{"orig":{"command":"a"}}}"#).unwrap();
            let p = make_preset(&conn, "g06-ab", &[("mcp-m1", "mcp")], &[]);
            let b_bytes = br#"{"mcpServers":{"external":{"command":"b"}}}"#.to_vec();
            let b_clone = b_bytes.clone();
            BEFORE_RUN_MCP_BACKUP_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |mp: &Path| {
                    std::fs::write(mp, &b_clone).unwrap();
                }));
            });
            let err = apply_preset_engine(home, &conn, &p, false).unwrap_err();
            BEFORE_RUN_MCP_BACKUP_HOOK.with(|h| *h.borrow_mut() = None);
            assert!(err.contains("ANTIGRAVITY_MCP_STALE_REVISION"), "{err}");
            assert_eq!(std::fs::read(&mcp_path).unwrap(), b_bytes);
            assert!(
                work_runs(home).is_empty(),
                "run_dir must not leave mcp-original: {:?}",
                work_runs(home)
            );
        }

        // 2) 无 -> 有（原本不存在，备份读取前外部新建）
        {
            let t = tempfile::tempdir().unwrap();
            let home = t.path();
            let conn = mem();
            std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
            std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
            let mcp_path = ag_mcp::config_path(home);
            let p = make_preset(&conn, "g06-np", &[("mcp-m1", "mcp")], &[]);
            let b_bytes = br#"{"mcpServers":{"created":{"command":"ext"}}}"#.to_vec();
            let b_clone = b_bytes.clone();
            BEFORE_RUN_MCP_BACKUP_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |mp: &Path| {
                    std::fs::create_dir_all(mp.parent().unwrap()).unwrap();
                    std::fs::write(mp, &b_clone).unwrap();
                }));
            });
            let err = apply_preset_engine(home, &conn, &p, false).unwrap_err();
            BEFORE_RUN_MCP_BACKUP_HOOK.with(|h| *h.borrow_mut() = None);
            assert!(err.contains("ANTIGRAVITY_MCP_STALE_REVISION"), "{err}");
            assert_eq!(std::fs::read(&mcp_path).unwrap(), b_bytes);
            assert!(
                work_runs(home).is_empty(),
                "leftover: {:?}",
                work_runs(home)
            );
        }

        // 3) 有 -> 无（原本存在，备份读取前外部删除）
        {
            let t = tempfile::tempdir().unwrap();
            let home = t.path();
            let conn = mem();
            std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
            std::fs::write(home.join(".tuvis/mcp/m1.json"), r#"{"command":"demo"}"#).unwrap();
            let mcp_path = ag_mcp::config_path(home);
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(&mcp_path, r#"{"mcpServers":{"orig":{"command":"a"}}}"#).unwrap();
            let p = make_preset(&conn, "g06-pn", &[("mcp-m1", "mcp")], &[]);
            BEFORE_RUN_MCP_BACKUP_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(|mp: &Path| {
                    let _ = std::fs::remove_file(mp);
                }));
            });
            let err = apply_preset_engine(home, &conn, &p, false).unwrap_err();
            BEFORE_RUN_MCP_BACKUP_HOOK.with(|h| *h.borrow_mut() = None);
            assert!(err.contains("ANTIGRAVITY_MCP_STALE_REVISION"), "{err}");
            assert!(!mcp_path.exists());
            assert!(
                work_runs(home).is_empty(),
                "leftover: {:?}",
                work_runs(home)
            );
        }
    }

    #[test]
    fn agy_r3_g09_preview_distinguishes_mcp_remove_disable_and_keep() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let conn = mem();
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m-a.json"), r#"{"command":"cmd-a"}"#).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m-b.json"), r#"{"command":"cmd-b"}"#).unwrap();
        std::fs::write(home.join(".tuvis/mcp/m-c.json"), r#"{"command":"cmd-c"}"#).unwrap();

        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        // 原配置：A 不存在，B 原为 disabled=true（带自有字段），C 原为 enabled
        std::fs::write(
            &mcp_path,
            r#"{
  "mcpServers": {
    "m-b": {"command": "orig-b", "disabled": true, "custom": 42},
    "m-c": {"command": "orig-c"}
  }
}"#,
        )
        .unwrap();

        // 预设 1：引入 A、启用 B、保留 C
        let p1 = make_preset(
            &conn,
            "g09-p1",
            &[("mcp-m-a", "mcp"), ("mcp-m-b", "mcp"), ("mcp-m-c", "mcp")],
            &[],
        );
        let prev1 = preview_apply_engine(home, &conn, &p1).unwrap();
        let ca1 = prev1
            .antigravity_scope_changes
            .iter()
            .find(|c| c.extension_id == "mcp-m-a")
            .unwrap();
        assert_eq!(ca1.action, "create");
        let cb1 = prev1
            .antigravity_scope_changes
            .iter()
            .find(|c| c.extension_id == "mcp-m-b")
            .unwrap();
        assert_eq!(cb1.action, "enable");
        apply_preset_engine(home, &conn, &p1, false).unwrap();

        // 预设 2：仅保留 C，退出 A（应 Remove）和 B（应 Disable）
        let p2 = make_preset(&conn, "g09-p2", &[("mcp-m-c", "mcp")], &[]);
        let prev2 = preview_apply_engine(home, &conn, &p2).unwrap();
        let ca2 = prev2
            .antigravity_scope_changes
            .iter()
            .find(|c| c.extension_id == "mcp-m-a")
            .unwrap();
        assert_eq!(
            ca2.action, "remove",
            "A must preview as remove, not disable"
        );
        assert!(
            !prev2.to_disable.contains(&"mcp-m-a".to_string()),
            "removed MCP must not be listed in generic to_disable: {:?}",
            prev2.to_disable
        );
        let cb2 = prev2
            .antigravity_scope_changes
            .iter()
            .find(|c| c.extension_id == "mcp-m-b")
            .unwrap();
        assert_eq!(cb2.action, "disable");
        assert!(prev2.to_disable.contains(&"mcp-m-b".to_string()));
        assert!(
            !prev2
                .antigravity_scope_changes
                .iter()
                .any(|c| c.extension_id == "mcp-m-c"),
            "unchanged C must not appear in changes"
        );

        // 落盘后验证：A 消失且只计 removed=1，B 恢复 disabled=true 且只计 disabled=1，C 保留且计入 success=1
        let apply_p2 = apply_preset_engine(home, &conn, &p2, false).unwrap();
        assert_eq!(apply_p2.removed, vec!["mcp-m-a".to_string()]);
        assert_eq!(apply_p2.disabled, vec!["mcp-m-b".to_string()]);
        assert_eq!(apply_p2.success, 1);
        let (view, _) = ag_mcp::read_snapshot(&mcp_path).unwrap();
        let servers = view.as_object().unwrap();
        assert!(!servers.contains_key("m-a"), "A must be removed");
        assert_eq!(
            servers["m-b"].get("disabled").and_then(|v| v.as_bool()),
            Some(true)
        );
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert_eq!(
            raw["mcpServers"]["m-b"]
                .get("custom")
                .and_then(|v| v.as_i64()),
            Some(42)
        );
        assert!(servers.contains_key("m-c"));
    }

    #[test]
    fn agy_r5_i07_mixed_to_skill_only_blocked_by_manual_recovery_while_pure_skill_allowed() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let conn = mem();
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{"m1":{"command":"npx"}}}"#).unwrap();

        let src_skill = home.join(".tuvis/skills/alpha");
        std::fs::create_dir_all(&src_skill).unwrap();
        std::fs::write(src_skill.join("SKILL.md"), "# Alpha\n").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &crate::database::ExtensionRecord {
                id: "skill-alpha".into(),
                kind: "skill".into(),
                name: "alpha".into(),
                description: None,
                source_path: src_skill.to_string_lossy().into(),
                source_url: None,
                version: None,
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            },
        )
        .unwrap();
        crate::database::insert_extension_on(
            &conn,
            &crate::database::ExtensionRecord {
                id: "mcp-m1".into(),
                kind: "mcp".into(),
                name: "m1".into(),
                description: None,
                source_path: String::new(),
                source_url: None,
                version: None,
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            },
        )
        .unwrap();

        let p_skill_only = make_preset(
            &conn,
            "skill-only",
            &[("skill-alpha", "skill")],
            &[("skill-alpha", "shared")],
        );
        let p_mixed = make_preset(
            &conn,
            "mixed",
            &[("skill-alpha", "skill"), ("mcp-m1", "mcp")],
            &[("skill-alpha", "shared"), ("mcp-m1", "shared")],
        );

        // 1) 无 MCP 基底时：即使存在人工恢复锁，纯 Skill 预设预览不阻塞且应用正常通过
        dao::record_manual_recovery_from_error_conn(
            &conn,
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=/tmp/mcp.json | preserved=/tmp/mcp.bak | reason=r1",
            None,
        )
        .unwrap();
        let prev_pure = preview_apply_engine(home, &conn, &p_skill_only).unwrap();
        assert!(!prev_pure.touches_mcp);
        assert!(!prev_pure.mcp_manual_recovery_blocked);
        apply_preset_engine(home, &conn, &p_skill_only, false).unwrap();

        // 2) 解除恢复后，应用混合预设（建立 MCP 基底与接管），然后再插入人工恢复锁
        dao::clear_mcp_manual_recoveries_conn(&conn).unwrap();
        apply_preset_engine(home, &conn, &p_mixed, false).unwrap();
        assert!(has_active_mcp_base_conn(&conn).unwrap());
        dao::record_manual_recovery_from_error_conn(
            &conn,
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=/tmp/mcp.json | preserved=/tmp/mcp.bak | reason=r2",
            None,
        )
        .unwrap();

        // 3) 混合预设 → 纯 Skill 预设：因需要退出/恢复旧 MCP，预览标记 touches_mcp=true & blocked=true，后端拒绝执行
        let prev_back = preview_apply_engine(home, &conn, &p_skill_only).unwrap();
        assert!(prev_back.touches_mcp);
        assert!(prev_back.mcp_manual_recovery_blocked);
        let err_apply = apply_preset_engine(home, &conn, &p_skill_only, false).unwrap_err();
        assert!(
            err_apply.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
            "{err_apply}"
        );

        // 4) 存在人工恢复锁时恢复默认同样被预览标阻并被后端拒绝
        let prev_rest = preview_restore_engine(home, &conn).unwrap();
        assert!(prev_rest.touches_mcp);
        assert!(prev_rest.mcp_manual_recovery_blocked);
        let err_rest = restore_preset_engine(home, &conn, false).unwrap_err();
        assert!(
            err_rest.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
            "{err_rest}"
        );
    }

    #[test]
    fn agy_r5_i08_structured_cleanup_warning_preserves_chinese_and_space_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let residue = tmp.path().join("中文 目录").join("quarantine item");
        let w = deploy::cleanup_warning_from_legacy_text(
            "skill-demo",
            "deploy",
            &residue,
            "identity mismatch",
            true,
        );
        assert_eq!(w.extension_id, "skill-demo");
        assert_eq!(w.operation, "deploy");
        assert!(w.business_committed);
        assert_eq!(w.residue_path, residue.to_string_lossy().to_string());
        assert!(w.residue_path.contains("中文 目录"));
    }

    fn j05_open_file_db(db_path: &Path) -> Connection {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(db_path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        dao::ensure_tables_conn(&conn).unwrap();
        crate::database::dao::agent_tool::ensure_tool_rows_conn(&conn).unwrap();
        crate::database::dao::agent_tool::set_tool_enabled_conn(&conn, TOOL, true);
        conn
    }

    fn j05_seed_skill_and_mcp(home: &Path, conn: &Connection, skill_name: &str, mcp_name: &str) {
        make_skill(home, skill_name, "J05");
        std::fs::create_dir_all(home.join(".tuvis/mcp")).unwrap();
        std::fs::write(
            home.join(format!(".tuvis/mcp/{mcp_name}.json")),
            r#"{"command":"demo"}"#,
        )
        .unwrap();
        crate::database::insert_extension_on(
            conn,
            &crate::database::ExtensionRecord {
                id: format!("skill-{skill_name}"),
                kind: "skill".into(),
                name: skill_name.into(),
                description: None,
                source_path: repo_skill_path(home, skill_name).to_string_lossy().into(),
                source_url: None,
                version: None,
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            },
        )
        .unwrap();
        crate::database::insert_extension_on(
            conn,
            &crate::database::ExtensionRecord {
                id: format!("mcp-{mcp_name}"),
                kind: "mcp".into(),
                name: mcp_name.into(),
                description: None,
                source_path: String::new(),
                source_url: None,
                version: None,
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            },
        )
        .unwrap();
    }

    struct J05UnfinishedBatch {
        preset_id: String,
        mcp_path: PathBuf,
        backup_path: PathBuf,
        orig_bytes: Vec<u8>,
        after_bytes: Vec<u8>,
    }

    fn j05_setup_unfinished_batch(
        home: &Path,
        conn: &Connection,
        include_skill: bool,
        with_manual_lock: bool,
    ) -> J05UnfinishedBatch {
        j05_seed_skill_and_mcp(home, conn, "alpha", "m1");
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let orig_bytes = br#"{"mcpServers":{"native":{"command":"keep"}}}"#.to_vec();
        let orig_sha = ag_mcp::sha256_hex(&orig_bytes);

        let run_dir = deploy::work_root(home)
            .join("preset-runs")
            .join("run-j05-unfinished");
        std::fs::create_dir_all(&run_dir).unwrap();
        let backup_path = run_dir.join("mcp-original");
        std::fs::write(&backup_path, &orig_bytes).unwrap();

        // 构造有效基底快照（使 restore_preset_engine_expected 必然进入恢复流程）。
        let base_mcp_backup = deploy::work_root(home)
            .join("preset-base")
            .join("mcp-original");
        std::fs::create_dir_all(base_mcp_backup.parent().unwrap()).unwrap();
        std::fs::write(&base_mcp_backup, &orig_bytes).unwrap();
        let after_bytes =
            br#"{"mcpServers":{"native":{"command":"keep"},"m1":{"command":"demo"}}}"#.to_vec();
        let after_sha = ag_mcp::sha256_hex(&after_bytes);
        capture_base_snapshot(home, conn).unwrap();
        dao::save_base_mcp_conn(
            conn,
            &dao::BaseMcpRecord {
                tool_id: TOOL.into(),
                backup_path: Some(base_mcp_backup.to_string_lossy().into_owned()),
                original_sha: orig_sha.clone(),
                applied_sha: after_sha.clone(),
                original_existed: true,
            },
        )
        .unwrap();

        let preset_id = if include_skill {
            make_preset(
                conn,
                "j05-mixed",
                &[("skill-alpha", "skill"), ("mcp-m1", "mcp")],
                &[("skill-alpha", "shared"), ("mcp-m1", "shared")],
            )
        } else {
            make_preset(conn, "j05-mcp-only", &[("mcp-m1", "mcp")], &[])
        };

        std::fs::write(&mcp_path, &after_bytes).unwrap();

        let header_detail = StepDetail {
            run_dir: Some(run_dir.to_string_lossy().into()),
            mcp_original_backup: Some(backup_path.to_string_lossy().into()),
            mcp_original_existed: Some(true),
            mcp_original_sha: Some(orig_sha.clone()),
            ..Default::default()
        };
        log_step(conn, &preset_id, 0, "run_start", "__run__", &header_detail).unwrap();

        let mut next_order = 1;
        if include_skill {
            deploy::deploy_skill_engine(
                home,
                conn,
                "skill-alpha",
                "alpha",
                Scope::Shared,
                &repo_skill_path(home, "alpha"),
            )
            .unwrap();
            let dep = dao::get_deployment_conn(conn, "skill-alpha")
                .unwrap()
                .unwrap();
            let skill_detail = StepDetail {
                before: None,
                after: Some(dep.clone()),
                name: Some("alpha".into()),
                skill_scope: Some("shared".into()),
                skill_target: Some(dep.target_key.clone()),
                skill_digest: Some(dep.deployed_digest.clone()),
                skill_revision: Some(dep.revision),
                run_dir: Some(run_dir.to_string_lossy().into()),
                ..Default::default()
            };
            let skill_pid = log_step(
                conn,
                &preset_id,
                next_order,
                "skill_apply",
                "skill-alpha",
                &skill_detail,
            )
            .unwrap();
            set_step_phase(conn, skill_pid, "applied", &skill_detail).unwrap();
            next_order += 1;
        }

        let mcp_detail = StepDetail {
            name: Some("m1".into()),
            mcp_original_backup: Some(backup_path.to_string_lossy().into()),
            mcp_original_existed: Some(true),
            mcp_original_sha: Some(orig_sha),
            mcp_after_sha: Some(after_sha),
            mcp_after_existed: Some(true),
            run_dir: Some(run_dir.to_string_lossy().into()),
            ..Default::default()
        };
        let mcp_pid = log_step(
            conn,
            &preset_id,
            next_order,
            "mcp_apply",
            "mcp-m1",
            &mcp_detail,
        )
        .unwrap();
        set_step_phase(conn, mcp_pid, "applied", &mcp_detail).unwrap();

        if with_manual_lock {
            let err_msg = format!(
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target={} | preserved={} | reason=j05_unfinished_lock",
                mcp_path.to_string_lossy(),
                backup_path.to_string_lossy()
            );
            dao::record_manual_recovery_from_error_conn(conn, &err_msg, None).unwrap();
        }

        J05UnfinishedBatch {
            preset_id,
            mcp_path,
            backup_path,
            orig_bytes,
            after_bytes,
        }
    }

    #[test]
    fn agy_r6_j05_startup_rescan_apply_restore_respect_mcp_manual_recovery_lock_without_partial_rollback(
    ) {
        // 1) actions::scan_deployments_report 可达重扫入口（MCP 未完成批次）+ 同文件人工锁
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);
            let batch = j05_setup_unfinished_batch(home, &conn, false, true);
            drop(conn);

            let conn = j05_open_file_db(&db_path);
            let report = crate::services::resource::antigravity::actions::scan_deployments_report(
                home, &conn, true,
            )
            .unwrap();
            assert!(
                report
                    .iter()
                    .any(|m| m.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED")),
                "启动/重扫入口命中人工恢复锁必须阻断: {report:?}"
            );
            assert_eq!(std::fs::read(&batch.mcp_path).unwrap(), batch.after_bytes);
            assert_eq!(std::fs::read(&batch.backup_path).unwrap(), batch.orig_bytes);
            let progress = dao::list_preset_progress_conn(&conn, &batch.preset_id, TOOL).unwrap();
            assert!(
                !progress.is_empty() && progress.iter().all(|r| r.phase != "rolled_back"),
                "命中人工锁时不得回滚任何步骤: {progress:?}"
            );
        }

        // 2) 含已完成 Skill 步骤 + 未完成 MCP 步骤：直接恢复 / apply / restore 均阻断且不做部分回滚
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);
            let batch = j05_setup_unfinished_batch(home, &conn, true, true);
            let p_next = make_preset(
                &conn,
                "j05-next-skill",
                &[("skill-alpha", "skill")],
                &[("skill-alpha", "shared")],
            );
            drop(conn);

            let conn = j05_open_file_db(&db_path);
            let assert_preserved = |conn: &Connection| {
                assert_eq!(std::fs::read(&batch.mcp_path).unwrap(), batch.after_bytes);
                assert_eq!(std::fs::read(&batch.backup_path).unwrap(), batch.orig_bytes);
                assert!(Scope::Shared.dir(home).join("alpha").is_dir());
                assert!(dao::get_deployment_conn(conn, "skill-alpha")
                    .unwrap()
                    .is_some());
                let progress =
                    dao::list_preset_progress_conn(conn, &batch.preset_id, TOOL).unwrap();
                assert_eq!(progress.len(), 3);
                assert!(
                    progress.iter().all(|r| r.phase != "rolled_back"),
                    "禁止部分回滚 Skill 步骤或标记 rolled_back: {progress:?}"
                );
            };

            // 2a) apply_preset_engine_inner（带写入计数）与 apply_preset_engine_expected
            let write_calls = std::sync::atomic::AtomicUsize::new(0);
            let err_apply =
                apply_preset_engine_inner(home, &conn, &p_next, false, None, &|path, rev, op| {
                    write_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ag_mcp::write_config(path, rev, op)
                })
                .unwrap_err();
            assert!(
                err_apply.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
                "{err_apply}"
            );
            assert_eq!(write_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_preserved(&conn);

            let err_apply_pub =
                apply_preset_engine_expected(home, &conn, &p_next, false, None).unwrap_err();
            assert!(
                err_apply_pub.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
                "{err_apply_pub}"
            );
            assert_preserved(&conn);

            // 2b) restore_preset_engine_expected
            let err_restore = restore_preset_engine_expected(home, &conn, false, None).unwrap_err();
            assert!(
                err_restore.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
                "{err_restore}"
            );
            assert_preserved(&conn);

            // 3a) 解除人工锁并重读确认后再次恢复：归属成立时恢复一次
            dao::clear_mcp_manual_recoveries_conn(&conn).unwrap();
            let msgs = recover_unfinished_preset_engine(home, &conn).unwrap();
            assert!(!msgs.is_empty());
            assert_eq!(std::fs::read(&batch.mcp_path).unwrap(), batch.orig_bytes);
            assert!(dao::get_deployment_conn(&conn, "skill-alpha")
                .unwrap()
                .is_none());
            assert!(!has_unfinished_preset_step(&conn).unwrap());
            assert!(
                dao::list_preset_progress_conn(&conn, &batch.preset_id, TOOL)
                    .unwrap()
                    .iter()
                    .all(|r| r.phase == "rolled_back")
            );
        }

        // 3b) 解除人工锁前/后期间若正式文件被外部修改，再次恢复继续保留冲突
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);
            let batch = j05_setup_unfinished_batch(home, &conn, true, true);
            dao::clear_mcp_manual_recoveries_conn(&conn).unwrap();
            let external_bytes =
                br#"{"mcpServers":{"external":{"command":"manual-edit"}}}"#.to_vec();
            std::fs::write(&batch.mcp_path, &external_bytes).unwrap();
            drop(conn);

            let conn = j05_open_file_db(&db_path);
            let err = recover_unfinished_preset_engine(home, &conn).unwrap_err();
            assert!(
                err.contains("ANTIGRAVITY_MCP_STALE_REVISION")
                    || err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"),
                "外部修改必须保留冲突: {err}"
            );
            assert_eq!(std::fs::read(&batch.mcp_path).unwrap(), external_bytes);
        }
    }

    #[test]
    fn agy_r6_j05_lock_table_read_failure_blocks_mcp_recovery_while_pure_skill_path_unaffected() {
        // 场景 a：锁表读取失败（非法列类型导致 SELECT 报错）且存在会写 MCP 的未完成批次时，必须 fail-closed 阻断且零写入
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);
            let batch = j05_setup_unfinished_batch(home, &conn, true, false);
            conn.execute(
                "INSERT INTO antigravity_mcp_manual_recoveries
                 (recovery_key, target, preserved, reason, revision_tag, created_at)
                 VALUES (zeroblob(4), 't', 'p', 'r', NULL, '2026-01-01T00:00:00Z')",
                [],
            )
            .unwrap();
            drop(conn);

            let conn = j05_open_file_db(&db_path);
            let err = recover_unfinished_preset_engine(home, &conn).unwrap_err();
            assert!(
                err.contains("ANTIGRAVITY_DATABASE_READ_FAIL"),
                "锁表读取失败必须 fail-closed: {err}"
            );
            assert_eq!(std::fs::read(&batch.mcp_path).unwrap(), batch.after_bytes);
            assert!(Scope::Shared.dir(home).join("alpha").is_dir());
            let progress = dao::list_preset_progress_conn(&conn, &batch.preset_id, TOOL).unwrap();
            assert!(
                progress.iter().all(|r| r.phase != "rolled_back"),
                "锁表读取失败时不得执行任何回滚写入: {progress:?}"
            );
        }

        // 场景 b：纯 Skill 预设且无 MCP 基底（即使正式 MCP 文件损坏为非法 JSON），恢复 / 应用 / 恢复默认均不读取损坏 MCP 文件且正常完成
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);
            j05_seed_skill_and_mcp(home, &conn, "alpha", "m1");
            let mcp_path = ag_mcp::config_path(home);
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            let corrupt_mcp = b"{corrupt json without closing";
            std::fs::write(&mcp_path, corrupt_mcp).unwrap();

            let p_skill = make_preset(
                &conn,
                "j05-pure-skill",
                &[("skill-alpha", "skill")],
                &[("skill-alpha", "shared")],
            );

            // 未完成纯 Skill 批次恢复不读损坏 MCP 文件
            let skill_pid = log_step(
                &conn,
                &p_skill,
                1,
                "skill_apply",
                "skill-alpha",
                &StepDetail {
                    skill_scope: Some("shared".into()),
                    skill_target: Some(
                        Scope::Shared
                            .dir(home)
                            .join("alpha")
                            .to_string_lossy()
                            .into(),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
            set_step_phase(
                &conn,
                skill_pid,
                "prepared",
                &StepDetail {
                    skill_scope: Some("shared".into()),
                    skill_target: Some(
                        Scope::Shared
                            .dir(home)
                            .join("alpha")
                            .to_string_lossy()
                            .into(),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
            recover_unfinished_preset_engine(home, &conn).unwrap();

            apply_preset_engine(home, &conn, &p_skill, false).unwrap();
            assert!(Scope::Shared.dir(home).join("alpha").is_dir());
            assert_eq!(std::fs::read(&mcp_path).unwrap(), corrupt_mcp);

            restore_preset_engine(home, &conn, false).unwrap();
            assert!(!Scope::Shared.dir(home).join("alpha").exists());
            assert_eq!(std::fs::read(&mcp_path).unwrap(), corrupt_mcp);
        }

        // 场景 c：已有 MCP 基底切换到纯 Skill 预设时，有锁必须阻断；无锁时正常恢复旧 MCP 基底
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);
            j05_seed_skill_and_mcp(home, &conn, "alpha", "m1");
            let mcp_path = ag_mcp::config_path(home);
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            let orig_bytes = br#"{"mcpServers":{"native":{"command":"keep"}}}"#.to_vec();
            std::fs::write(&mcp_path, &orig_bytes).unwrap();

            let p_mixed = make_preset(
                &conn,
                "j05-mixed-base",
                &[("skill-alpha", "skill"), ("mcp-m1", "mcp")],
                &[("skill-alpha", "shared"), ("mcp-m1", "shared")],
            );
            let p_skill = make_preset(
                &conn,
                "j05-skill-only",
                &[("skill-alpha", "skill")],
                &[("skill-alpha", "shared")],
            );

            apply_preset_engine(home, &conn, &p_mixed, false).unwrap();
            let mixed_bytes = std::fs::read(&mcp_path).unwrap();
            assert!(String::from_utf8_lossy(&mixed_bytes).contains("m1"));

            let lock_err = format!(
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target={} | preserved=/tmp/p | reason=j05_c",
                mcp_path.to_string_lossy()
            );
            dao::record_manual_recovery_from_error_conn(&conn, &lock_err, None).unwrap();

            let err = apply_preset_engine(home, &conn, &p_skill, false).unwrap_err();
            assert!(
                err.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
                "已有 MCP 基底切纯 Skill 有锁必须阻断: {err}"
            );
            assert_eq!(std::fs::read(&mcp_path).unwrap(), mixed_bytes);

            dao::clear_mcp_manual_recoveries_conn(&conn).unwrap();
            apply_preset_engine(home, &conn, &p_skill, false).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&std::fs::read(&mcp_path).unwrap())
                    .unwrap(),
                serde_json::from_slice::<serde_json::Value>(&orig_bytes).unwrap()
            );
        }
    }

    #[test]
    fn agy_r6_j10_preset_switch_and_restore_preserve_structured_cleanup_warning_details() {
        // 场景 a + c：预设切换停用路径在业务已提交后清理受管副本失败，保留结构化告警明细；
        // 重启后 reopen 文件库 + scan_deployments_report 仍可查到含中文/空格/分号路径的未清理残余。
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("测试 目录;A");
            std::fs::create_dir_all(&home).unwrap();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);

            j05_seed_skill_and_mcp(&home, &conn, "alpha", "m1");
            j05_seed_skill_and_mcp(&home, &conn, "beta", "m2");
            let p_a = make_preset(
                &conn,
                "j10-a",
                &[("skill-alpha", "skill")],
                &[("skill-alpha", "shared")],
            );
            let p_b = make_preset(&conn, "j10-b", &[], &[]);

            let res_a = apply_preset_engine(&home, &conn, &p_a, false).unwrap();
            assert!(res_a.cleanup_warnings.is_empty());
            assert!(res_a.cleanup_warning_details.is_empty());

            deploy::set_after_quarantine_move_hook_for_test(|_orig, trash| {
                std::fs::write(
                    trash.join("references/probe.txt"),
                    "EXTERNAL_MODIFIED_J10_A",
                )
                .unwrap();
            });
            let res_switch = apply_preset_engine(&home, &conn, &p_b, false).unwrap();
            assert!(res_switch.failures.is_empty(), "{:?}", res_switch.failures);
            assert!(
                res_switch.conflicts.is_empty(),
                "{:?}",
                res_switch.conflicts
            );
            assert!(res_switch.disabled.contains(&"skill-alpha".to_string()));
            assert!(
                !res_switch.cleanup_warnings.is_empty(),
                "切换停用清理失败应返回 cleanup_warnings"
            );
            let detail = res_switch
                .cleanup_warning_details
                .iter()
                .find(|d| d.extension_id == "skill-alpha")
                .expect("预设切换停用路径必须传递结构化 cleanup_warning_details");
            assert_eq!(detail.operation, "disable");
            assert!(detail.business_committed);
            assert!(
                detail.residue_path.contains("测试 目录;A"),
                "residue_path 应保留中文、空格与分号: {}",
                detail.residue_path
            );
            assert!(
                Path::new(&detail.residue_path).exists(),
                "residue_path 应指向真实保留现场: {}",
                detail.residue_path
            );
            assert!(!detail.reason.is_empty());
            drop(conn);

            // 场景 c：重启后 reopen 数据库，残余与隔离记录仍可查
            let conn_reopened = j05_open_file_db(&db_path);
            let scan = crate::services::resource::antigravity::actions::scan_deployments_report(
                &home,
                &conn_reopened,
                true,
            )
            .unwrap();
            assert!(
                !scan.is_empty(),
                "重启后存在未清理残余时资源扫描仍应报告: {scan:?}"
            );
            let ops = dao::list_operations_conn(&conn_reopened).unwrap();
            assert!(
                ops.iter().any(|op| op.extension_id == "skill-alpha"),
                "重启后未清理操作日志仍应保留: {ops:?}"
            );
            assert!(Path::new(&detail.residue_path).exists());
        }

        // 场景 b1：恢复默认撤销路径（目标存在分支 before_missing = false）清理失败时传递结构化告警；无残余时为空
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("测试 目录;B");
            std::fs::create_dir_all(&home).unwrap();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);

            j05_seed_skill_and_mcp(&home, &conn, "alpha", "m1");
            let p_a = make_preset(
                &conn,
                "j10-restore",
                &[("skill-alpha", "skill")],
                &[("skill-alpha", "shared")],
            );

            // 无残余恢复默认时 cleanup_warning_details 为空
            apply_preset_engine(&home, &conn, &p_a, false).unwrap();
            let clean_restore = restore_preset_engine(&home, &conn, false).unwrap();
            assert!(clean_restore.cleanup_warnings.is_empty());
            assert!(clean_restore.cleanup_warning_details.is_empty());

            // 再次应用并触发恢复默认清理失败（目标存在分支）
            apply_preset_engine(&home, &conn, &p_a, false).unwrap();
            deploy::set_after_quarantine_move_hook_for_test(|_orig, trash| {
                std::fs::write(
                    trash.join("references/probe.txt"),
                    "EXTERNAL_MODIFIED_J10_B",
                )
                .unwrap();
            });
            let dirty_restore = restore_preset_engine(&home, &conn, false).unwrap();
            assert!(
                dirty_restore.conflicts.is_empty(),
                "{:?}",
                dirty_restore.conflicts
            );
            assert!(
                !dirty_restore.cleanup_warnings.is_empty(),
                "恢复默认清理失败应返回 cleanup_warnings"
            );
            let detail = dirty_restore
                .cleanup_warning_details
                .iter()
                .find(|d| d.extension_id == "skill-alpha")
                .expect("恢复默认撤销路径必须传递结构化 cleanup_warning_details");
            assert_eq!(detail.operation, "disable");
            assert!(detail.business_committed);
            assert!(detail.residue_path.contains("测试 目录;B"));
            assert!(Path::new(&detail.residue_path).exists());
            assert!(!detail.reason.is_empty());
        }

        // 场景 b2：恢复默认撤销路径（目标原本缺失分支 before_missing = true）清理失败/无残余不误报
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("测试 目录;B2");
            std::fs::create_dir_all(&home).unwrap();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);

            j05_seed_skill_and_mcp(&home, &conn, "alpha", "m1");
            let p_a = make_preset(
                &conn,
                "j10-restore-missing",
                &[("skill-alpha", "skill")],
                &[("skill-alpha", "shared")],
            );
            apply_preset_engine(&home, &conn, &p_a, false).unwrap();
            // 删除已部署目录模拟“目标原本缺失”
            std::fs::remove_dir_all(Scope::Shared.dir(&home).join("alpha")).unwrap();
            let restore_missing = restore_preset_engine(&home, &conn, false).unwrap();
            assert!(
                restore_missing.conflicts.is_empty(),
                "{:?}",
                restore_missing.conflicts
            );
            assert!(restore_missing.cleanup_warning_details.is_empty());
        }

        // 场景 b3：预设整体回滚时，已撤回步骤不得标为 business_committed = true
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("测试 目录;RB");
            std::fs::create_dir_all(&home).unwrap();
            let db_path = home.join(".tuvis/tuvis.db");
            let conn = j05_open_file_db(&db_path);

            j05_seed_skill_and_mcp(&home, &conn, "alpha", "m1");
            j05_seed_skill_and_mcp(&home, &conn, "beta", "m1");
            let p_a = make_preset(
                &conn,
                "j10-rb-a",
                &[("skill-alpha", "skill")],
                &[("skill-alpha", "shared")],
            );
            // 预设 B 停用 alpha 后启用存在外部占位冲突的 skill-beta 触发整批回滚
            let p_fail = make_preset(
                &conn,
                "j10-rb-fail",
                &[("skill-beta", "skill")],
                &[("skill-beta", "shared")],
            );
            apply_preset_engine(&home, &conn, &p_a, false).unwrap();
            let conflict_beta = home.join(".gemini/antigravity/skills/beta");
            std::fs::create_dir_all(&conflict_beta).unwrap();
            std::fs::write(conflict_beta.join("SKILL.md"), "# External Conflict\n").unwrap();

            deploy::set_after_quarantine_move_hook_for_test(|_orig, trash| {
                std::fs::write(
                    trash.join("references/probe.txt"),
                    "EXTERNAL_MODIFIED_J10_RB",
                )
                .unwrap();
            });
            let rb_res = apply_preset_engine(&home, &conn, &p_fail, false).unwrap();
            assert!(!rb_res.failures.is_empty(), "应触发预设整体回滚");
            assert!(
                rb_res
                    .cleanup_warning_details
                    .iter()
                    .all(|d| !d.business_committed),
                "预设整体回滚时已撤回步骤不得标为 businessCommitted: true: {:?}",
                rb_res.cleanup_warning_details
            );
        }
    }

    #[test]
    fn agy_r7_k05_preset_mcp_conflict_persists_before_rollback_and_startup_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let db_path = home.join(".tuvis/tuvis.db");
        let conn = j05_open_file_db(&db_path);
        j05_seed_skill_and_mcp(home, &conn, "alpha", "m1");
        let p_mcp = make_preset(
            &conn,
            "k05-mcp-preset",
            &[("mcp-m1", "mcp")],
            &[("mcp-m1", "shared")],
        );

        // 场景：启动恢复未完成的含 MCP 预设批次，rollback_applied 时 restore_from_snapshot_if_current 遭遇并发外改触发人工恢复冲突
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        let orig_content = r#"{"mcpServers":{"orig":{"command":"echo"}}}"#;
        let after_content = r#"{"mcpServers":{"orig":{"command":"echo"},"m1":{"command":"npx"}}}"#;
        std::fs::write(&mcp_path, orig_content).unwrap();
        let orig_rev = ag_mcp::read_revision(&mcp_path).sha256;
        std::fs::write(&mcp_path, after_content).unwrap();
        let after_rev = ag_mcp::read_revision(&mcp_path).sha256;
        let bak_path = deploy::work_root(home).join("k05-run/k05-orig.json");
        assert!(deploy::managed_work_path(home, &bak_path));
        std::fs::create_dir_all(bak_path.parent().unwrap()).unwrap();
        std::fs::write(&bak_path, orig_content).unwrap();

        let detail = StepDetail {
            mcp_original_backup: Some(bak_path.to_string_lossy().into()),
            mcp_original_existed: Some(true),
            mcp_original_sha: Some(orig_rev),
            mcp_after_sha: Some(after_rev),
            mcp_after_existed: Some(true),
            ..Default::default()
        };
        let pid = log_step(&conn, &p_mcp, 1, "mcp_apply", "mcp-m1", &detail).unwrap();
        set_step_phase(&conn, pid, "prepared", &detail).unwrap();

        // 在 replace_existing_checked 交换前、首次补偿前与二次补偿交换前连续触发外部修改，产生真实 ANTIGRAVITY_MCP_MANUAL_RECOVERY
        let hook_mcp_1 = mcp_path.clone();
        ag_mcp::set_before_exchange_hook_for_test(move || {
            std::fs::write(&hook_mcp_1, r#"{"mcpServers":{"ext1":{"command":"node"}}}"#).unwrap();
        });
        let hook_mcp_2 = mcp_path.clone();
        ag_mcp::set_before_compensate_hook_for_test(move || {
            std::fs::write(&hook_mcp_2, r#"{"mcpServers":{"ext2":{"command":"node"}}}"#).unwrap();
        });
        let hook_mcp_3 = mcp_path.clone();
        ag_mcp::set_before_second_compensate_swap_hook_for_test(move || {
            std::fs::write(&hook_mcp_3, r#"{"mcpServers":{"ext3":{"command":"node"}}}"#).unwrap();
        });
        let rec_res = recover_unfinished_preset_engine(home, &conn);

        let recs =
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn).unwrap();
        assert!(
            !recs.is_empty(),
            "startup preset recovery encountering new MCP manual recovery conflict must persist recovery record; rec_res={rec_res:?}"
        );
    }

    #[test]
    fn agy_r8_l04_mcp_persist_failure_stops_rollback_of_earlier_mcp_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let db_path = home.join(".tuvis/tuvis.db");
        let conn = j05_open_file_db(&db_path);
        j05_seed_skill_and_mcp(home, &conn, "alpha", "m1");
        j05_seed_skill_and_mcp(home, &conn, "beta", "m2");
        let p_two_mcp = make_preset(
            &conn,
            "l04-two-mcp",
            &[("mcp-m1", "mcp"), ("mcp-m2", "mcp")],
            &[("mcp-m1", "shared"), ("mcp-m2", "shared")],
        );
        let mcp_path = ag_mcp::config_path(home);
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, r#"{"mcpServers":{"native":{"command":"keep"}}}"#).unwrap();

        let call_idx = std::cell::Cell::new(0usize);
        let mut rollback_saw_overwrite = false;
        // 模拟：第一步 mcp-m1 写入成功，第二步 mcp-m2 触发手工恢复错误（但故意不带可解析 target 使落库返回 Ok(0)），
        // 此时 rollback_applied 绝不能继续对第一步 mcp-m1 执行 MCP 回滚写入！
        let res =
            apply_preset_engine_inner(home, &conn, &p_two_mcp, false, None, &|path, rev, op| {
                let idx = call_idx.get();
                call_idx.set(idx + 1);
                if idx == 0 {
                    ag_mcp::write_config(path, rev, op)
                } else {
                    Err("ANTIGRAVITY_MCP_MANUAL_RECOVERY: unparseable_missing_target".into())
                }
            })
            .unwrap();
        // 第一步写入的 m1 必须仍保留在 mcp_path 中（未被 rollback_applied 回滚覆盖）
        let disk = std::fs::read_to_string(&mcp_path).unwrap();
        if !disk.contains("m1") {
            rollback_saw_overwrite = true;
        }
        assert!(
            !rollback_saw_overwrite,
            "when MCP manual recovery occurs and DB persist returns Ok(0)/Err, earlier MCP step must not be rolled back; res={res:?}"
        );
        assert!(
            !res.conflicts.is_empty() || !res.failures.is_empty(),
            "persist failure / manual recovery must be reported"
        );
    }
}
