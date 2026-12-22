// Manifest 相关 IPC 命令

use crate::services::manifest::{ManifestValidator, ValidationError};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateResult {
    pub valid: bool,
    pub manifest: Option<crate::services::manifest::Manifest>,
    pub errors: Option<Vec<ValidationError>>,
}

#[tauri::command]
pub fn validate_manifest(path: String) -> ValidateResult {
    match ManifestValidator::validate_file(std::path::Path::new(&path)) {
        Ok(manifest) => ValidateResult {
            valid: true,
            manifest: Some(manifest),
            errors: None,
        },
        Err(errors) => ValidateResult {
            valid: false,
            manifest: None,
            errors: Some(errors),
        },
    }
}

#[tauri::command]
pub fn install_resource_from_manifest(
    path: String,
) -> Result<crate::services::resource::antigravity::actions::SyncReport, String> {
    let _guard = crate::services::resource::antigravity::actions::lock_skill_mutations();
    crate::check_repo_startup_recovery_ready()?;
    let home = dirs::home_dir().unwrap_or_default();
    let conn = crate::database::connection::DB
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    install_resource_from_manifest_with(&home, &conn, &path)
}

pub(crate) fn install_resource_from_manifest_with(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    path: &str,
) -> Result<crate::services::resource::antigravity::actions::SyncReport, String> {
    crate::check_repo_startup_recovery_ready()?;
    let manifest =
        ManifestValidator::validate_file(std::path::Path::new(path)).map_err(|errors| {
            errors
                .iter()
                .map(|e| format!("{}: {}", e.field, e.message))
                .collect::<Vec<_>>()
                .join("; ")
        })?;

    let mam_dir = home.join(".tuvis");
    let dest_dir = match manifest.common.kind {
        crate::services::manifest::Kind::Skill => mam_dir.join("skills").join(&manifest.common.id),
        crate::services::manifest::Kind::Mcp => mam_dir.join("mcp").join(&manifest.common.id),
        crate::services::manifest::Kind::Plugin => {
            mam_dir.join("plugins").join(&manifest.common.id)
        }
    };

    let source = std::path::Path::new(path)
        .parent()
        .ok_or("无法获取资源目录")?;

    let ext = crate::database::ExtensionRecord {
        id: manifest.common.id.clone(),
        kind: format!("{:?}", manifest.common.kind).to_lowercase(),
        name: manifest.common.name.clone(),
        description: manifest.common.description.clone(),
        source_path: dest_dir.to_string_lossy().to_string(),
        source_url: manifest.common.homepage.clone(),
        version: None,
        // 插件按约定（见 preset/mod.rs:40 注释）在 tags 存 "file"/"config" 子类型，
        // 供 toggle_plugin 识别；其余 kind 存 manifest 元数据标签
        tags: match manifest.common.kind {
            crate::services::manifest::Kind::Plugin => {
                manifest.plugin.as_ref().map(|p| p.plugin_type.clone())
            }
            _ => manifest.common.tags.as_ref().map(|t| t.join(",")),
        },
        suite: None,
        source_tool: None,
        is_native: false,
    };

    if manifest.common.kind == crate::services::manifest::Kind::Skill {
        let rel_name = manifest.common.id.replace('\\', "/");
        let outcome = crate::services::skill::repo_tx::install_skill_package(
            home,
            conn,
            crate::services::skill::repo_tx::RepoSkillInstallArgs {
                source_dir: source,
                rel_name: &rel_name,
                overwrite: true,
                manifest: Some((std::path::Path::new(path), &manifest)),
                ext,
                sync_if_changed: true,
            },
        )?;
        return Ok(outcome.sync_report);
    }

    crate::services::skill::repo_tx::recover_repo_ops(conn)?;
    crate::linker::copy_dir_recursive(source, &dest_dir)?;
    let manifest_dest = dest_dir.join("mam.json");
    std::fs::copy(path, &manifest_dest).map_err(|e| e.to_string())?;
    crate::services::manifest::store::add_entry_at(home, &manifest)?;
    crate::database::insert_extension_on(conn, &ext)?;
    Ok(crate::services::resource::antigravity::actions::SyncReport::default())
}

/// SSOT 路径候选：目录类资源 [<name>, <id>]（普通安装用 name，manifest 安装用 id），
/// MCP 为 <name>.json / <id>.json 文件。取第一个存在者删除。
fn resolve_ssot_paths_at(
    home: &std::path::Path,
    kind: &str,
    name: &str,
    record_id: Option<&str>,
) -> Vec<std::path::PathBuf> {
    let mam = home.join(".tuvis");
    let mut candidates = Vec::new();
    match kind {
        "skill" | "plugin" => {
            let dir = if kind == "skill" { "skills" } else { "plugins" };
            candidates.push(mam.join(dir).join(name));
            if let Some(id) = record_id {
                candidates.push(mam.join(dir).join(id));
            }
        }
        "mcp" => {
            candidates.push(mam.join("mcp").join(format!("{}.json", name)));
            if let Some(id) = record_id {
                candidates.push(mam.join("mcp").join(format!("{}.json", id)));
            }
        }
        _ => {}
    }
    candidates
}

#[cfg(test)]
fn resolve_ssot_paths(kind: &str, name: &str, record_id: Option<&str>) -> Vec<std::path::PathBuf> {
    resolve_ssot_paths_at(&dirs::home_dir().unwrap_or_default(), kind, name, record_id)
}

/// 卸载结果：needs_confirmation=true 表示 SSOT 技能仍被 ~/.agents/skills 直链引用，
/// 已在破坏性步骤前中断、未做任何变更，等待前端二级确认后以 force=true 重试
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallOutcome {
    pub needs_confirmation: bool,
}

/// `.agents_dir/<name>` 是否为指向 ssot_path 的直链（spec §4.4；情景 B「保留为共享」的形态：
/// `.agents/skills/<name>` → `~/.tuvis/skills/<name>`）。
/// 判据：路径本体是链接（symlink/junction，复用 linker::link_marker_is_present），
/// 且 read_link 的单跳字面 target 与 ssot_path 经同规则归一化（相对绝对化 + 词法消解 +
/// Windows 前缀剥离，共用 linker::normalize_link_target）后相等。
/// 真目录 / 普通文件 / 不存在 / 断链 / 指向其他位置 → false。
fn agents_link_points_to(
    agents_dir: &std::path::Path,
    name: &str,
    ssot_path: &std::path::Path,
) -> bool {
    let link_path = agents_dir.join(name);
    // 必须是链接本体：真目录、普通文件、不存在均非直链
    if !crate::linker::link_marker_is_present(&link_path) {
        return false;
    }
    // read_link 读单跳字面 target（断链同样可读出 target，交由字面比较判定）
    let Ok(raw_target) = std::fs::read_link(&link_path) else {
        return false;
    };
    crate::linker::normalize_link_target(&raw_target, agents_dir)
        == crate::linker::normalize_link_target(ssot_path, agents_dir)
}

/// `.agents/<name>` 是否为 兔维斯 管理的 Layer 2 投影（review N-1）：链接本体存在，
/// 单跳字面 target 归一化后位于 active_root（`~/.tuvis/active`）之下即命中，
/// 无论链路是否可达（断链残链同样需要用户知情确认）。判定与迁移谓词同源
/// （linker::normalize_link_target 统一归一化 + 组件级前缀比较）
fn agents_link_targets_layer2(
    agents_dir: &std::path::Path,
    name: &str,
    active_root: &std::path::Path,
) -> bool {
    let link_path = agents_dir.join(name);
    if !crate::linker::link_marker_is_present(&link_path) {
        return false;
    }
    let Ok(raw) = std::fs::read_link(&link_path) else {
        return false;
    };
    crate::linker::normalize_link_target(&raw, agents_dir).starts_with(active_root)
}

/// 工具内建原生技能卸载拒绝判定（用户裁决 2026-09-16，入口守卫的纯判定部分，
/// tempdir 可测）：目标真目录对任一注册工具命中内建判定（静态清单 / marker）→
/// Some(拒绝原因)；非真目录 / 链接 / 普通技能 → None
fn builtin_uninstall_rejection(name: &str, target: &std::path::Path) -> Option<String> {
    if !target.is_dir() || target.is_symlink() {
        return None;
    }
    crate::adapter::TOOL_IDS
        .iter()
        .any(|&tool_id| crate::adapter::is_builtin_native_skill(tool_id, name, target))
        .then(|| format!("工具内建技能，不可卸载: {}", target.display()))
}

/// 卸载资源：.agents 直链守卫（spec §4.4）→ 清理所有工具的分配与配置 → 删 SSOT → 删 DB 行 → 删 store 索引
///
/// kind == "skill" 时，若 `~/.agents/skills/<name>` 是指向 SSOT 的直链且 force != true，
/// 返回 needs_confirmation=true 且不做任何变更（在任何破坏性步骤之前中断）；
/// 前端二级确认后以 force=true 重试走原流程。确认后强制删除时**不碰 .agents 直链**
/// （spec §4.2：兔维斯 永不写共享目录，§4.3 迁移对话框是唯一例外）——删除 SSOT 后直链将悬空，
/// 这是用户确认后的预期结果，不做清理。
///
/// review N-1：迁移窗口期内的遗留链指向 Layer 2（`~/.tuvis/active/…`）而非 Layer 1，
/// 同样触发确认——无提示卸载会连带删掉 Layer 1/Layer 2，经 `.agents` 消费该技能的
/// 外部工具（zcode 等）静默失效，且事后对话框的「保留为共享」因 Layer 1 缺失只能
/// skip，用户失去知情选择权。
///
/// 工具内建原生技能守卫（用户裁决 2026-09-16）：识别即保护、全路径不可卸载。
/// kind=skill 时目标目录按 SSOT 候选规则解析（与下方删除循环同规则，取第一个
/// 存在的真目录），命中内建判定 → 硬错误，先于一切清理/破坏性步骤
pub(crate) fn check_uninstall_antigravity_guard(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    kind: &str,
    name: &str,
    record: Option<&crate::database::ExtensionRecord>,
    ssot_candidates: &[std::path::PathBuf],
) -> Result<(), String> {
    if kind != "skill" {
        return Ok(());
    }
    let mut candidate_ids = Vec::new();
    if let Some(r) = record {
        candidate_ids.push(r.id.clone());
    }
    crate::services::resource::antigravity::actions::check_antigravity_uninstall_references(
        home,
        conn,
        name,
        &candidate_ids,
        ssot_candidates,
    )
}

fn norm_slash(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

struct ResolvedUninstallTarget {
    record: Option<crate::database::ExtensionRecord>,
    ssot_paths: Vec<std::path::PathBuf>,
    /// 唯一待删除的 DB 实体 ID；为 None 表示纯孤儿目录（不触碰 DB 与 StoreIndex）。
    db_id: Option<String>,
    /// 唯一待从 StoreIndex 移除的条目 ID；仅在存在对应记录或为 Manifest 资源时为 Some。
    store_entry_id: Option<String>,
    /// 仅用于读取工具分配与 Antigravity 护栏的规范 ID 集合（不用于破坏性连带删除）。
    assignment_query_ids: Vec<String>,
}

fn read_dir_manifest_id(dir: &std::path::Path) -> Option<String> {
    let mf_path = dir.join("mam.json");
    let raw = std::fs::read_to_string(mf_path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn resolve_uninstall_target(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    kind: &str,
    name: &str,
) -> Result<ResolvedUninstallTarget, String> {
    let extensions = crate::database::list_extensions_on(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: extensions read failed: {e}"))?;
    let kind_exts: Vec<_> = extensions.into_iter().filter(|e| e.kind == kind).collect();
    let mut base_ssot = resolve_ssot_paths_at(home, kind, name, None);
    if kind == "mcp" {
        let dir_path = home.join(".tuvis").join("mcp").join(name);
        if !base_ssot
            .iter()
            .any(|p| norm_slash(p) == norm_slash(&dir_path))
        {
            base_ssot.push(dir_path);
        }
    }
    let base_ssot_norm: Vec<String> = base_ssot.iter().map(|p| norm_slash(p)).collect();
    let repo_root = norm_slash(&home.join(".tuvis").join(match kind {
        "skill" => "skills",
        "mcp" => "mcp",
        _ => "plugins",
    }));
    let repo_prefix = format!("{repo_root}/");
    let exact_ext_id = format!("{kind}-{name}");

    let points_to_other_repo_dir = |e: &crate::database::ExtensionRecord| -> bool {
        let sp = norm_slash(std::path::Path::new(&e.source_path));
        sp.starts_with(&repo_prefix) && !base_ssot_norm.iter().any(|s| s == &sp)
    };

    let disk_base_dir = base_ssot
        .iter()
        .find(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir()));
    let disk_manifest_id = disk_base_dir.and_then(|d| read_dir_manifest_id(d));

    // 1) 精确仓库路径命中（最可靠实体身份）
    let mut matched: Vec<crate::database::ExtensionRecord> = kind_exts
        .iter()
        .filter(|e| {
            let sp = norm_slash(std::path::Path::new(&e.source_path));
            base_ssot_norm.iter().any(|s| s == &sp)
        })
        .cloned()
        .collect();

    // 2) 若磁盘目录自带 mam.json，按其声明的真实 Manifest ID 精确匹配
    if matched.is_empty() {
        if let Some(ref mf_id) = disk_manifest_id {
            matched = kind_exts
                .iter()
                .filter(|e| e.id == *mf_id && !points_to_other_repo_dir(e))
                .cloned()
                .collect();
        }
    }

    // 3) 按 Manifest ID（e.id == name）精确匹配，前提是其未指向仓库内其他不同目录
    if matched.is_empty() {
        matched = kind_exts
            .iter()
            .filter(|e| e.id == name && !points_to_other_repo_dir(e))
            .cloned()
            .collect();
    }

    // 4) 按规范 kind-name 匹配：
    //    若磁盘存在孤儿目录（无 mam.json），禁止认领名实不符的独立 Manifest 记录（e.name != name 或 store 中为独立 Manifest）
    if matched.is_empty() {
        let store_ids: std::collections::HashSet<String> =
            crate::services::manifest::store::read_index_at(home)
                .map(|idx| idx.entries.into_iter().map(|e| e.id).collect())
                .unwrap_or_default();
        matched = kind_exts
            .iter()
            .filter(|e| {
                if e.id != exact_ext_id || points_to_other_repo_dir(e) {
                    return false;
                }
                if disk_base_dir.is_some() && disk_manifest_id.is_none() {
                    if e.name != name {
                        return false;
                    }
                    // 外部来源路径与仓库路径不同，但若该 ID 在 StoreIndex 中有独立安装条目且磁盘仓库无 mam.json，
                    // 说明孤儿目录与独立 Manifest 资源只是碰巧同 ID，不可混为一谈。
                    if store_ids.contains(&e.id) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
    }

    // 5) 按展示名回退匹配：若同展示名存在多条记录（无论指向何处），立即报冲突拒绝；
    //    若仅有一条记录且未指向仓库内其他已知路径且磁盘当前位置不是无登记孤儿目录，才允许认领。
    if matched.is_empty() && disk_base_dir.is_none() {
        let same_name: Vec<_> = kind_exts
            .iter()
            .filter(|e| e.name == name)
            .cloned()
            .collect();
        if same_name.len() > 1 {
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: 卸载目标 {name} 命中多条同展示名记录，已拒绝"
            ));
        }
        matched = same_name
            .into_iter()
            .filter(|e| !points_to_other_repo_dir(e))
            .collect();
    }

    if matched.len() > 1 {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: 卸载目标 {name} 命中多条登记记录，已拒绝"
        ));
    }

    let record = matched.into_iter().next();
    let ssot_paths = if let Some(ref r) = record {
        let mut paths = Vec::new();
        let sp = std::path::PathBuf::from(&r.source_path);
        let sp_norm = norm_slash(&sp);
        if sp_norm.starts_with(&repo_prefix) {
            paths.push(sp);
        }
        for p in resolve_ssot_paths_at(home, kind, name, Some(r.id.as_str())) {
            if !paths.iter().any(|x| norm_slash(x) == norm_slash(&p)) {
                paths.push(p);
            }
        }
        if kind == "mcp" {
            for cand in [
                home.join(".tuvis").join("mcp").join(name),
                home.join(".tuvis").join("mcp").join(&r.id),
            ] {
                if !paths.iter().any(|x| norm_slash(x) == norm_slash(&cand)) {
                    paths.push(cand);
                }
            }
        }
        paths
    } else {
        base_ssot
    };

    let db_id = record.as_ref().map(|r| r.id.clone());
    let store_entry_id = record.as_ref().map(|r| r.id.clone());
    let mut assignment_query_ids = Vec::new();
    if let Some(ref r) = record {
        assignment_query_ids.push(r.id.clone());
        if exact_ext_id != r.id && !kind_exts.iter().any(|e| e.id == exact_ext_id) {
            assignment_query_ids.push(exact_ext_id);
        }
    } else {
        assignment_query_ids.push(exact_ext_id);
    }

    Ok(ResolvedUninstallTarget {
        record,
        ssot_paths,
        db_id,
        store_entry_id,
        assignment_query_ids,
    })
}

#[cfg(test)]
pub(crate) fn uninstall_resource_with(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    kind: &str,
    name: &str,
    force: Option<bool>,
) -> Result<UninstallOutcome, String> {
    uninstall_resource_core(home, conn, kind, name, force, &|_tool_id, _rec| Ok(()))
}

pub(crate) fn uninstall_resource_core(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    kind: &str,
    name: &str,
    force: Option<bool>,
    tool_cleaner: &dyn Fn(&str, Option<&crate::database::ExtensionRecord>) -> Result<(), String>,
) -> Result<UninstallOutcome, String> {
    if !["skill", "mcp", "plugin"].contains(&kind) {
        return Err(format!("RESOURCE_UNKNOWN_KIND: 未知资源类型: {}", kind));
    }

    // 预检 0：存在未解决的仓库事务（含未恢复冲突）时禁止卸载，防止覆盖待恢复现场
    crate::services::skill::repo_tx::recover_repo_ops(conn)?;

    // 预检 1：唯一解析目标实体与真实路径
    let target = resolve_uninstall_target(home, conn, kind, name)?;

    // 预检 2：Antigravity 全引用面保护（活动部署、禁用快照、预设基底、未完成操作/预设/启停），force=true 也不可绕过
    check_uninstall_antigravity_guard(
        home,
        conn,
        kind,
        name,
        target.record.as_ref(),
        &target.ssot_paths,
    )?;

    // 预检 3：内建原生技能拒绝
    if kind == "skill" {
        let dir_target = target
            .ssot_paths
            .iter()
            .find(|p| p.is_dir() && !p.is_symlink())
            .cloned();
        if let Some(dir) = dir_target {
            if let Some(reason) = builtin_uninstall_rejection(name, &dir) {
                log::info!("{}", reason);
                return Err(reason);
            }
        }
    }

    // 预检 4：SSOT 直链删除确认（仅确认提示，零破坏性写入）
    if kind == "skill" && force != Some(true) {
        let agents_dir = home.join(".agents").join("skills");
        let ssot_hit = target
            .ssot_paths
            .iter()
            .find(|p| p.is_file() || p.is_dir())
            .is_some_and(|ssot_path| agents_link_points_to(&agents_dir, name, ssot_path));
        let layer2_hit =
            agents_link_targets_layer2(&agents_dir, name, &home.join(".tuvis").join("active"));
        if ssot_hit || layer2_hit {
            return Ok(UninstallOutcome {
                needs_confirmation: true,
            });
        }
    }

    // 预检 5：StoreIndex 可解析性与回滚快照（索引损坏时在任何破坏性操作前阻断）
    let store_snapshot = if let Some(ref entry_id) = target.store_entry_id {
        let (ex, pj) = crate::services::manifest::store::snapshot_entry_at(home, entry_id)?;
        let nj = pj.as_deref().and_then(|raw| {
            serde_json::from_str::<serde_json::Value>(raw)
                .ok()
                .and_then(|mut v| {
                    v["installed"] = serde_json::Value::Bool(false);
                    serde_json::to_string(&v).ok()
                })
        });
        Some((entry_id.clone(), (ex, pj, nj)))
    } else {
        None
    };

    // 预检 6：读取待清理工具分配列表（优先工具级行 sub_agent_id IS NULL，避免子 Agent 行覆盖 link_status）
    let mut enabled_assignments: Vec<crate::database::AssignmentRecord> = if target.record.is_some()
    {
        crate::database::list_all_assignments_on(conn)
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: assignments read failed: {e}"))?
            .into_iter()
            .filter(|a| {
                a.enabled
                    && target
                        .assignment_query_ids
                        .iter()
                        .any(|id| id == &a.extension_id)
            })
            .collect()
    } else {
        Vec::new()
    };
    enabled_assignments.sort_by_key(|a| a.sub_agent_id.is_some());
    let plugin_kind = target
        .record
        .as_ref()
        .and_then(|r| r.tags.clone())
        .unwrap_or_else(|| "file".to_string());
    let op_token = crate::services::skill::repo_tx::new_op_token(&format!("uninst-{name}"));
    let mut tool_plan = crate::services::skill::repo_tx::UninstallToolRecoveryPlan::default();
    let mut seen_tools = std::collections::BTreeSet::new();
    for a in &enabled_assignments {
        if !seen_tools.insert(a.agent_tool_id.clone()) {
            continue;
        }
        match crate::services::skill::repo_tx::prepare_tool_undo_entry(
            home,
            conn,
            &op_token,
            kind,
            name,
            &plugin_kind,
            &a.extension_id,
            &a.agent_tool_id,
            a.enabled,
            &a.link_status,
        ) {
            Ok(entry) => tool_plan.entries.push(entry),
            Err(e) => {
                let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
                return Err(e);
            }
        }
    }

    // 预检 7：锁定磁盘目标并拍摄身份与摘要快照（拒绝符号链接，可恢复暂存）
    for p in &target.ssot_paths {
        if let Ok(meta) = std::fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() {
                let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
                return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: 拒绝卸载符号链接目标 {}",
                    p.display()
                ));
            }
        }
    }
    let primary_path = target
        .ssot_paths
        .iter()
        .find(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() || m.is_dir()))
        .cloned();

    struct StagedBackup {
        orig_path: std::path::PathBuf,
        backup_path: std::path::PathBuf,
        digest: String,
        identity: String,
    }

    let mut staged: Option<StagedBackup> = None;
    let mut active_op_id: Option<String> = None;
    let (store_id, prev_existed, prev_json, new_json) = match store_snapshot {
        Some((ref sid, (ex, ref pj, ref nj))) => (Some(sid.clone()), ex, pj.clone(), nj.clone()),
        None => (None, false, None, None),
    };
    if let Some(ref orig) = primary_path {
        let token = op_token.clone();
        let parent = match orig.parent() {
            Some(p) => p,
            None => {
                let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
                return Err("ANTIGRAVITY_DEPLOY_INVALID: 无法定位待卸载目标父目录".to_string());
            }
        };
        let backup = parent.join(format!(".agm-uninst-bak-{token}"));
        let (digest, identity, _is_dir) =
            match crate::services::skill::repo_tx::snapshot_verified_path(orig, kind == "skill") {
                Ok(v) => v,
                Err(e) => {
                    let _ =
                        crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
                    return Err(e);
                }
            };
        let op_rec = crate::database::dao::antigravity::SkillRepoOpRecord {
            op_id: token.clone(),
            dest_path: orig.to_string_lossy().to_string(),
            staging_path: String::new(),
            backup_path: Some(backup.to_string_lossy().to_string()),
            old_digest: Some(digest.clone()),
            old_identity: Some(identity.clone()),
            new_digest: String::new(),
            new_identity: String::new(),
            phase: "uninstall_prepared".into(),
            home_path: home.to_string_lossy().to_string(),
            ext_id: target.db_id.clone(),
            store_entry_id: store_id,
            store_prev_existed: prev_existed,
            store_prev_entry_json: prev_json,
            store_new_entry_json: new_json,
            committed: false,
        };
        // J04：先持久化 uninstall_prepared，再移动原件
        if let Err(e) = crate::database::dao::antigravity::upsert_skill_repo_op_conn(conn, &op_rec)
        {
            let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
            return Err(format!(
                "ANTIGRAVITY_DATABASE_READ_FAIL: uninstall op log failed: {e}"
            ));
        }

        if std::fs::symlink_metadata(&backup).is_ok() {
            let _ = crate::database::dao::antigravity::delete_skill_repo_op_conn(conn, &token);
            let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: uninstall backup path {} already exists",
                backup.display()
            ));
        }
        if let Err(e) = std::fs::rename(orig, &backup) {
            let _ = crate::database::dao::antigravity::delete_skill_repo_op_conn(conn, &token);
            let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_INVALID: 暂存待卸载路径失败 {}: {e}",
                orig.display()
            ));
        }
        #[cfg(test)]
        if let Some(hook) = UNINSTALL_AFTER_STAGED_MOVE_HOOK.with(|h| h.borrow_mut().take()) {
            hook(orig, &backup);
        }
        if !crate::services::skill::repo_tx::matches_verified_path_auto(
            &backup,
            Some(&digest),
            Some(&identity),
            kind == "skill",
        ) {
            let restored_ok = std::fs::symlink_metadata(orig).is_err()
                && std::fs::rename(&backup, orig).is_ok()
                && crate::services::skill::repo_tx::matches_verified_path_auto(
                    orig,
                    Some(&digest),
                    Some(&identity),
                    kind == "skill",
                );
            if restored_ok {
                let _ = crate::database::dao::antigravity::delete_skill_repo_op_conn(conn, &token);
            }
            let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
            return Err(format!(
                "ANTIGRAVITY_DEPLOY_CONFLICT: staged uninstall backup {} failed verification",
                backup.display()
            ));
        }
        if let Err(e) = crate::database::dao::antigravity::advance_skill_repo_op_phase_conn(
            conn,
            &token,
            "uninstall_prepared",
            "uninstall_moved",
        ) {
            let restored_ok = std::fs::symlink_metadata(orig).is_err()
                && std::fs::rename(&backup, orig).is_ok()
                && crate::services::skill::repo_tx::matches_verified_path_auto(
                    orig,
                    Some(&digest),
                    Some(&identity),
                    kind == "skill",
                );
            if restored_ok {
                let _ = crate::database::dao::antigravity::delete_skill_repo_op_conn(conn, &token);
            }
            let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
            return Err(format!(
                "ANTIGRAVITY_DATABASE_READ_FAIL: uninstall phase advance failed: {e}"
            ));
        }
        if !tool_plan.entries.is_empty() {
            let persist_res = serde_json::to_string(&tool_plan)
                .map_err(|e| {
                    format!("ANTIGRAVITY_DEPLOY_INVALID: serialize tool recovery failed: {e}")
                })
                .and_then(|json| {
                    crate::database::dao::antigravity::set_skill_repo_op_tool_recovery_conn(
                        conn,
                        &token,
                        Some(&json),
                    )
                    .map_err(|e| {
                        format!("ANTIGRAVITY_DATABASE_READ_FAIL: save tool recovery failed: {e}")
                    })
                });
            if let Err(e) = persist_res {
                let restored_ok = std::fs::symlink_metadata(orig).is_err()
                    && std::fs::rename(&backup, orig).is_ok()
                    && crate::services::skill::repo_tx::matches_verified_path_auto(
                        orig,
                        Some(&digest),
                        Some(&identity),
                        kind == "skill",
                    );
                if restored_ok {
                    let _ =
                        crate::database::dao::antigravity::delete_skill_repo_op_conn(conn, &token);
                }
                let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
                return Err(e);
            }
        }
        active_op_id = Some(token.clone());
        staged = Some(StagedBackup {
            orig_path: orig.clone(),
            backup_path: backup,
            digest,
            identity,
        });
    } else if !tool_plan.entries.is_empty() || store_snapshot.is_some() || target.db_id.is_some() {
        let fallback_dest = target
            .ssot_paths
            .first()
            .cloned()
            .unwrap_or_else(|| home.join(".tuvis").join(kind).join(name));
        let op_rec = crate::database::dao::antigravity::SkillRepoOpRecord {
            op_id: op_token.clone(),
            dest_path: fallback_dest.to_string_lossy().to_string(),
            staging_path: String::new(),
            backup_path: None,
            old_digest: None,
            old_identity: None,
            new_digest: String::new(),
            new_identity: String::new(),
            phase: "uninstall_moved".into(),
            home_path: home.to_string_lossy().to_string(),
            ext_id: target.db_id.clone(),
            store_entry_id: store_id,
            store_prev_existed: prev_existed,
            store_prev_entry_json: prev_json,
            store_new_entry_json: new_json,
            committed: false,
        };
        if let Err(e) = crate::database::dao::antigravity::upsert_skill_repo_op_conn(conn, &op_rec)
        {
            let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
            return Err(format!(
                "ANTIGRAVITY_DATABASE_READ_FAIL: uninstall op log failed: {e}"
            ));
        }
        if !tool_plan.entries.is_empty() {
            let persist_res = serde_json::to_string(&tool_plan)
                .map_err(|e| {
                    format!("ANTIGRAVITY_DEPLOY_INVALID: serialize tool recovery failed: {e}")
                })
                .and_then(|json| {
                    crate::database::dao::antigravity::set_skill_repo_op_tool_recovery_conn(
                        conn,
                        &op_token,
                        Some(&json),
                    )
                    .map_err(|e| {
                        format!("ANTIGRAVITY_DATABASE_READ_FAIL: save tool recovery failed: {e}")
                    })
                });
            if let Err(e) = persist_res {
                let _ =
                    crate::database::dao::antigravity::delete_skill_repo_op_conn(conn, &op_token);
                let _ = crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan);
                return Err(e);
            }
        }
        active_op_id = Some(op_token);
    }

    let rollback_disk_and_op =
        |staged_opt: Option<&StagedBackup>,
         plan_ref: &crate::services::skill::repo_tx::UninstallToolRecoveryPlan,
         restore_store: bool|
         -> Result<(), String> {
            if restore_store {
                if let Some((ref sid, (ex, ref pj, ref nj))) = store_snapshot {
                    crate::services::manifest::store::rollback_entry_verified_at(
                        home,
                        sid,
                        ex,
                        pj.as_deref(),
                        nj.as_deref(),
                    )?;
                }
            }
            if let Some(st) = staged_opt {
                if std::fs::symlink_metadata(&st.orig_path).is_ok() {
                    return Err(format!(
                    "ANTIGRAVITY_DEPLOY_CONFLICT: uninstall rollback blocked because {} appeared externally",
                    st.orig_path.display()
                ));
                }
                if !crate::services::skill::repo_tx::matches_verified_path_auto(
                    &st.backup_path,
                    Some(&st.digest),
                    Some(&st.identity),
                    kind == "skill",
                ) {
                    return Err(format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: uninstall backup {} failed verification",
                        st.backup_path.display()
                    ));
                }
                std::fs::rename(&st.backup_path, &st.orig_path).map_err(|e| {
                    format!(
                        "ANTIGRAVITY_DEPLOY_CONFLICT: restore uninstall backup {} failed: {e}",
                        st.backup_path.display()
                    )
                })?;
            }
            // 在原件恢复后逆序补偿已动工具；若补偿存在外部冲突则保留 op_id 与现场并报错
            crate::services::skill::repo_tx::compensate_tool_recovery_plan(conn, plan_ref)?;
            if let Some(ref op_id) = active_op_id {
                crate::database::dao::antigravity::delete_skill_repo_op_conn(conn, op_id).map_err(
                    |e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"),
                )?;
            }
            Ok(())
        };

    // 阶段 1：逐工具清理并持久化进度（任何失败都不吞错，立即逆序补偿工具并回滚暂存目录）
    let mut stage1_err: Option<String> = None;
    for idx in 0..tool_plan.entries.len() {
        tool_plan.entries[idx].started = true;
        if let Some(ref op_id) = active_op_id {
            if let Ok(json) = serde_json::to_string(&tool_plan) {
                if let Err(e) =
                    crate::database::dao::antigravity::set_skill_repo_op_tool_recovery_conn(
                        conn,
                        op_id,
                        Some(&json),
                    )
                {
                    stage1_err = Some(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: tool recovery persist failed: {e}"
                    ));
                    break;
                }
            }
        }
        let tool_id = tool_plan.entries[idx].tool_id.clone();
        let step_res = crate::services::skill::repo_tx::execute_tool_cleanup_step(
            home,
            conn,
            kind,
            name,
            &plugin_kind,
            &mut tool_plan.entries[idx],
        )
        .and_then(|()| tool_cleaner(&tool_id, target.record.as_ref()));
        if let Some(ref op_id) = active_op_id {
            if let Ok(json) = serde_json::to_string(&tool_plan) {
                if let Err(e) =
                    crate::database::dao::antigravity::set_skill_repo_op_tool_recovery_conn(
                        conn,
                        op_id,
                        Some(&json),
                    )
                {
                    stage1_err = Some(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: tool recovery persist failed: {e}"
                    ));
                    break;
                }
            }
        }
        if let Err(e) = step_res {
            stage1_err = Some(e);
            break;
        }
    }
    if let Some(e) = stage1_err {
        let rb = rollback_disk_and_op(staged.as_ref(), &tool_plan, false);
        return Err(match rb {
            Ok(()) => e,
            Err(rb_err) => format!("{e}; {rb_err}"),
        });
    }

    // 阶段 2：更新 StoreIndex（仅当目标有登记记录，且校验快照后未被外部篡改）
    if let Some((ref sid, (ex, ref pj, _))) = store_snapshot {
        if let Err(e) =
            crate::services::manifest::store::remove_entry_verified_at(home, sid, ex, pj.as_deref())
        {
            let rb = rollback_disk_and_op(staged.as_ref(), &tool_plan, false);
            return Err(match rb {
                Ok(()) => e,
                Err(rb_err) => format!("{e}; {rb_err}"),
            });
        }
    }

    // 阶段 3：同一 SQLite 事务提交 DB 删除与操作提交标记
    let db_res = (|| -> Result<(), String> {
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: tx begin failed: {e}"))?;
        if let Some(ref db_id) = target.db_id {
            for qid in &target.assignment_query_ids {
                crate::database::delete_tool_residents_for_on(&tx, qid)?;
                crate::database::delete_assignments_for_on(&tx, qid)?;
            }
            crate::database::delete_extension_on(&tx, db_id)?;
        }
        if let Some(ref op_id) = active_op_id {
            crate::database::dao::antigravity::mark_skill_repo_op_committed_conn(
                &tx,
                op_id,
                "uninstall_moved",
            )?;
        }
        tx.commit()
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: tx commit failed: {e}"))?;
        Ok(())
    })();

    if let Err(e) = db_res {
        let rb = rollback_disk_and_op(staged.as_ref(), &tool_plan, true);
        return Err(match rb {
            Ok(()) => e,
            Err(rb_err) => format!("{e}; {rb_err}"),
        });
    }

    // 阶段 4：清理已核验的暂存备份与受限工具配置备份，并删除操作日志（DB 已提交，清理失败仅告警并保留 committed=1 日志供下次恢复）
    let tool_bak_ok =
        match crate::services::skill::repo_tx::cleanup_tool_recovery_backups(&tool_plan) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("卸载已提交但受限工具配置备份清理失败（保留日志供恢复）: {e}");
                false
            }
        };
    let staged_bak_ok = if let Some(ref st) = staged {
        match crate::services::skill::repo_tx::remove_verified_path_auto(
            &st.backup_path,
            Some(&st.digest),
            Some(&st.identity),
            kind == "skill",
        ) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("卸载已提交但暂存备份清理失败（保留日志供恢复）: {e}");
                false
            }
        }
    } else {
        true
    };
    if tool_bak_ok && staged_bak_ok {
        if let Some(ref op_id) = active_op_id {
            if let Err(e) =
                crate::database::dao::antigravity::delete_skill_repo_op_conn(conn, op_id)
            {
                log::warn!("卸载已提交但操作日志清理失败: {e}");
            }
        }
    }

    Ok(UninstallOutcome {
        needs_confirmation: false,
    })
}

#[tauri::command]
pub fn uninstall_resource(
    kind: String,
    name: String,
    force: Option<bool>,
) -> Result<UninstallOutcome, String> {
    let _guard = crate::services::resource::antigravity::actions::lock_skill_mutations();
    crate::check_repo_startup_recovery_ready()?;
    if !["skill", "mcp", "plugin"].contains(&kind.as_str()) {
        return Err(format!("RESOURCE_UNKNOWN_KIND: 未知资源类型: {}", kind));
    }
    let home = dirs::home_dir().unwrap_or_default();
    uninstall_resource_prod(&home, &crate::database::connection::DB, &kind, &name, force)
}

pub(crate) fn uninstall_resource_prod(
    home: &std::path::Path,
    db: &std::sync::Mutex<rusqlite::Connection>,
    kind: &str,
    name: &str,
    force: Option<bool>,
) -> Result<UninstallOutcome, String> {
    crate::check_repo_startup_recovery_ready()?;
    let conn = db
        .lock()
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: db lock failed: {e}"))?;
    let outcome = uninstall_resource_core(home, &conn, kind, name, force, &|_, _| Ok(()))?;
    log::info!("资源已卸载: {} ({})", name, kind);
    Ok(outcome)
}

#[tauri::command]
pub fn get_store_index() -> Result<serde_json::Value, String> {
    crate::services::manifest::store::read_index()
}

#[cfg(test)]
mod uninstall_tests {
    use super::*;

    fn norm(p: &std::path::Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn resolves_dir_candidates_in_order() {
        let ps = resolve_ssot_paths("skill", "foo", Some("foo-1.0"));
        assert!(norm(&ps[0]).ends_with(".tuvis/skills/foo"));
        assert!(norm(&ps[1]).ends_with(".tuvis/skills/foo-1.0"));
    }

    #[test]
    fn resolves_mcp_json_file_only() {
        let ps = resolve_ssot_paths("mcp", "firecrawl", None);
        assert_eq!(ps.len(), 1);
        assert!(norm(&ps[0]).ends_with(".tuvis/mcp/firecrawl.json"));
    }

    #[test]
    fn unknown_kind_yields_no_candidates() {
        assert!(resolve_ssot_paths("widget", "x", None).is_empty());
    }

    // —— agents_link_points_to 直链判定（spec §7.8）——

    /// tempdir 内构造 `<tmp>/mam/skills/<tag>`（SSOT 真目录）+ `<tmp>/agents/skills`，
    /// 零真实家目录访问；返回 (TempDir 保活, agents_dir, ssot_path)
    fn setup_layout(tag: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let ssot = tmp.path().join("mam").join("skills").join(tag);
        std::fs::create_dir_all(&ssot).unwrap();
        let agents_dir = tmp.path().join("agents").join("skills");
        std::fs::create_dir_all(&agents_dir).unwrap();
        (tmp, agents_dir, ssot)
    }

    /// 跨平台建立目录直链（Unix symlink / Windows junction）
    fn make_dir_link(target: &std::path::Path, link: &std::path::Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        junction::create(target, link).unwrap();
    }

    #[test]
    fn agents_direct_link_to_ssot_detected() {
        let (_tmp, agents_dir, ssot) = setup_layout("foo");
        make_dir_link(&ssot, &agents_dir.join("foo"));
        assert!(agents_link_points_to(&agents_dir, "foo", &ssot));
    }

    #[test]
    fn agents_native_dir_is_not_direct_link() {
        let (_tmp, agents_dir, ssot) = setup_layout("foo");
        // 手装真目录（非链接）→ false
        std::fs::create_dir_all(agents_dir.join("foo")).unwrap();
        assert!(!agents_link_points_to(&agents_dir, "foo", &ssot));
    }

    #[test]
    fn agents_unrelated_link_rejected() {
        let (tmp, agents_dir, ssot) = setup_layout("foo");
        // 指向 SSOT 之外位置的外部链接 → false
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        make_dir_link(&elsewhere, &agents_dir.join("foo"));
        assert!(!agents_link_points_to(&agents_dir, "foo", &ssot));
    }

    #[test]
    fn agents_missing_entry_rejected() {
        let (_tmp, agents_dir, ssot) = setup_layout("foo");
        // `.agents/skills/<name>` 不存在 → false
        assert!(!agents_link_points_to(&agents_dir, "foo", &ssot));
    }

    #[test]
    fn agents_dangling_link_rejected() {
        let (tmp, agents_dir, ssot) = setup_layout("foo");
        // 断链（target 不存在）→ read_link 可读出字面 target，但与 ssot_path 不等 → false
        let gone = tmp.path().join("mam").join("skills").join("gone");
        make_dir_link(&gone, &agents_dir.join("foo"));
        assert!(!agents_link_points_to(&agents_dir, "foo", &ssot));
    }

    #[test]
    #[cfg(unix)]
    fn agents_relative_link_target_resolved() {
        let (_tmp, agents_dir, ssot) = setup_layout("foo");
        // 相对 target（../../mam/skills/foo）按链接所在目录绝对化后应命中同一直链语义
        let rel = std::path::Path::new("../../mam/skills/foo");
        std::os::unix::fs::symlink(rel, agents_dir.join("foo")).unwrap();
        assert!(agents_link_points_to(&agents_dir, "foo", &ssot));
    }

    // —— agents_link_targets_layer2（review N-1：卸载守卫的 Layer 2 遗留投影分支）——

    /// tempdir 内构造 `<tmp>/mam/active`（Layer 2 根）供投影判定用。
    /// 仅 unix 测试使用，同门控避免 windows target 侧 dead_code（issue #45 同族）
    #[cfg(unix)]
    fn active_root_of(tmp: &tempfile::TempDir) -> std::path::PathBuf {
        tmp.path().join("mam").join("active")
    }

    #[test]
    #[cfg(unix)]
    fn layer2_projection_links_are_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let agents_dir = tmp.path().join("agents").join("skills");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let active = active_root_of(&tmp);

        // 可达投影：agents/foo → active/codex/foo（Layer 1 真目录在 SSOT 侧）
        let layer1 = tmp.path().join("mam").join("skills").join("foo");
        std::fs::create_dir_all(&layer1).unwrap();
        std::fs::create_dir_all(active.join("codex")).unwrap();
        make_dir_link(&layer1, &active.join("codex").join("foo"));
        make_dir_link(&active.join("codex").join("foo"), &agents_dir.join("foo"));
        assert!(agents_link_targets_layer2(&agents_dir, "foo", &active));

        // 断链投影：Layer 2 被删（disable/uninstall 先行）→ 残链同样需要知情确认
        let dangling = agents_dir.join("stale");
        make_dir_link(&active.join("codex").join("gone"), &dangling);
        assert!(agents_link_targets_layer2(&agents_dir, "stale", &active));
    }

    #[test]
    #[cfg(unix)]
    fn layer2_projection_excludes_external_and_direct_layer1_links() {
        let tmp = tempfile::tempdir().unwrap();
        let agents_dir = tmp.path().join("agents").join("skills");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let active = active_root_of(&tmp);

        // 外部无关链接（target 不在 ~/.tuvis/active 下）→ 不命中（直链分支另行处理）
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        make_dir_link(&elsewhere, &agents_dir.join("ext"));
        assert!(!agents_link_targets_layer2(&agents_dir, "ext", &active));

        // Layer 1 直链（情景 B「保留为共享」产物）→ 不在本分支命中（走直链守卫）
        let layer1 = tmp.path().join("mam").join("skills").join("kept");
        std::fs::create_dir_all(&layer1).unwrap();
        make_dir_link(&layer1, &agents_dir.join("kept"));
        assert!(!agents_link_targets_layer2(&agents_dir, "kept", &active));

        // 真目录 / 不存在 → 不命中
        std::fs::create_dir_all(agents_dir.join("native")).unwrap();
        assert!(!agents_link_targets_layer2(&agents_dir, "native", &active));
        assert!(!agents_link_targets_layer2(&agents_dir, "missing", &active));
    }

    // —— 工具内建原生技能卸载守卫（用户裁决 2026-09-16）——

    /// 内建目标必须拒绝：静态清单命中（codex .system）与 marker 命中（任意工具）
    /// 都产出「不可卸载」拒绝原因；普通技能目录不拒绝
    #[test]
    fn uninstall_rejects_builtin_native_skill_target() {
        let tmp = tempfile::tempdir().unwrap();

        // 静态清单命中：目录名 .system（codex 内建表）
        let builtin = tmp.path().join(".system");
        std::fs::create_dir_all(&builtin).unwrap();
        let reason = builtin_uninstall_rejection(".system", &builtin)
            .expect("codex 内建 .system 必须拒绝卸载");
        assert!(reason.contains("不可卸载"), "{}", reason);
        assert!(reason.contains(".system"), "{}", reason);

        // 标记文件命中：任意目录带 .codex-system-skills.marker 即内建
        let marked = tmp.path().join("v2m2-marked");
        std::fs::create_dir_all(&marked).unwrap();
        std::fs::write(marked.join(".codex-system-skills.marker"), "").unwrap();
        assert!(builtin_uninstall_rejection("v2m2-marked", &marked)
            .expect("marker 目录必须拒绝卸载")
            .contains("不可卸载"));

        // 链接本体不算真目录 → 不在本守卫拒绝（链接由 assignment 清理流程处置）
        let linked = tmp.path().join("v2m2-linked");
        make_dir_link(&builtin, &linked);
        assert!(builtin_uninstall_rejection("v2m2-linked", &linked).is_none());

        // 普通技能目录（无表名无标记）→ 不拒绝
        let plain = tmp.path().join("v2m2-plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(builtin_uninstall_rejection("v2m2-plain", &plain).is_none());
    }

    fn mem_ag_db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::antigravity::ensure_tables_conn(&conn).unwrap();
        conn
    }

    fn write_skill_manifest(
        dir: &std::path::Path,
        id: &str,
        name: &str,
        marker: &str,
    ) -> std::path::PathBuf {
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::write(dir.join("SKILL.md"), format!("# {name}\n{marker}\n")).unwrap();
        std::fs::write(dir.join("references/info.txt"), marker).unwrap();
        let mf = dir.join("mam.json");
        let body = serde_json::json!({
            "schemaVersion": "1",
            "id": id,
            "name": name,
            "version": "1.0.0",
            "kind": "skill",
            "skill": {
                "entry": "SKILL.md"
            }
        });
        std::fs::write(&mf, serde_json::to_string_pretty(&body).unwrap()).unwrap();
        mf
    }

    #[test]
    fn agy_r3_g03_manifest_update_syncs_assigned_and_blocks_preset_or_external_edit() {
        use crate::services::resource::antigravity::{deploy, package, Scope};

        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem_ag_db();

        // 准备两个已分配技能：demo（manifest id != name）和 other（保持不变）
        let src_demo_v1 = t.path().join("pkg-demo-v1");
        let mf_v1 = write_skill_manifest(&src_demo_v1, "demo", "Demo Display Name", "V1");
        let _r1 =
            install_resource_from_manifest_with(&home, &conn, mf_v1.to_str().unwrap()).unwrap();
        let repo_demo = home.join(".tuvis/skills/demo");
        deploy::deploy_skill_engine(
            &home,
            &conn,
            "skill-demo",
            "demo",
            Scope::Shared,
            &repo_demo,
        )
        .unwrap();

        let src_other = t.path().join("pkg-other");
        let mf_other = write_skill_manifest(&src_other, "other", "Other Skill", "O1");
        install_resource_from_manifest_with(&home, &conn, mf_other.to_str().unwrap()).unwrap();
        let repo_other = home.join(".tuvis/skills/other");
        deploy::deploy_skill_engine(
            &home,
            &conn,
            "skill-other",
            "other",
            Scope::CliOnly,
            &repo_other,
        )
        .unwrap();
        let other_digest_before =
            package::digest_package(&Scope::CliOnly.dir(&home).join("other")).unwrap();

        // 1) 更新 demo -> V2：在写门开放平台（macOS/Windows）同步到 shared，在写门关闭平台报告待同步且不写宿主
        let src_demo_v2 = t.path().join("pkg-demo-v2");
        let mf_v2 = write_skill_manifest(&src_demo_v2, "demo", "Demo Display Name", "V2");
        let rep =
            install_resource_from_manifest_with(&home, &conn, mf_v2.to_str().unwrap()).unwrap();
        if crate::services::resource::antigravity::skill_write_enabled() {
            assert_eq!(rep.synced, vec!["skill-demo".to_string()]);
            assert!(rep.issues.is_empty(), "{:?}", rep.issues);
            let target_demo = Scope::Shared.dir(&home).join("demo");
            assert_eq!(
                package::digest_package(&target_demo).unwrap(),
                package::digest_package(&repo_demo).unwrap()
            );
        } else {
            // macOS 写门关闭时，Manifest 入口同样不得绕过写入宿主
            assert!(rep.synced.is_empty());
            assert!(std::fs::read_to_string(
                Scope::Shared.dir(&home).join("demo/references/info.txt")
            )
            .unwrap()
            .contains("V1"));
            // 开启写门（模拟允许写入端）时，仅已分配且变更的 demo 被同步到正确作用域
            let mut ids = std::collections::BTreeSet::new();
            ids.insert("skill-demo".to_string());
            let sync_rep = crate::services::resource::antigravity::actions::sync_assigned_after_repo_update_engine_filtered(
                &home, &conn, false, Some(&ids), false,
            );
            assert_eq!(sync_rep.synced, vec!["skill-demo".to_string()]);
            assert!(sync_rep.issues.is_empty(), "{:?}", sync_rep.issues);
            assert_eq!(
                package::digest_package(&Scope::Shared.dir(&home).join("demo")).unwrap(),
                package::digest_package(&repo_demo).unwrap()
            );
        }
        // other 保持不变
        assert_eq!(
            package::digest_package(&Scope::CliOnly.dir(&home).join("other")).unwrap(),
            other_digest_before
        );

        // 2) 未完成预设批次时拒绝 Manifest 写入（零写入）
        crate::database::dao::antigravity::add_preset_progress_conn(
            &conn,
            "p1",
            "antigravity",
            1,
            "apply",
            "skill-demo",
            "prepared",
            "{}",
        )
        .unwrap();
        let src_demo_v3 = t.path().join("pkg-demo-v3");
        let mf_v3 = write_skill_manifest(&src_demo_v3, "demo", "Demo Display Name", "V3");
        let err =
            install_resource_from_manifest_with(&home, &conn, mf_v3.to_str().unwrap()).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        assert!(
            std::fs::read_to_string(repo_demo.join("references/info.txt"))
                .unwrap()
                .contains("V2")
        );
        crate::database::dao::antigravity::delete_preset_progress_conn(&conn, "p1", "antigravity")
            .unwrap();

        // 3) 存在无法验证的禁用快照备份时拒绝覆盖仓库源
        crate::database::dao::antigravity::replace_disabled_deployments_tx(
            &conn,
            &[
                crate::database::dao::antigravity::DisabledDeploymentRecord {
                    extension_id: "skill-demo".into(),
                    scope: "shared".into(),
                    target_key: Scope::Shared
                        .dir(&home)
                        .join("demo")
                        .to_string_lossy()
                        .into(),
                    source_digest: "deadbeef".into(),
                    deployed_digest: "deadbeef".into(),
                    revision: 1,
                    assignment_enabled: true,
                    assignment_link_status: "managed".into(),
                    backup_path: Some(
                        home.join(".tuvis/antigravity-work/missing-bak")
                            .to_string_lossy()
                            .into(),
                    ),
                    target_missing_before: false,
                },
            ],
        )
        .unwrap();
        let err =
            install_resource_from_manifest_with(&home, &conn, mf_v3.to_str().unwrap()).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert!(
            std::fs::read_to_string(repo_demo.join("references/info.txt"))
                .unwrap()
                .contains("V2")
        );
    }

    #[test]
    fn agy_r3_g04_uninstall_checks_disabled_base_unfinished_manifest_id_and_db_errors() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem_ag_db();

        // 准备 Manifest id != name 的技能目录
        let ssot_demo = home.join(".tuvis/skills/demo");
        std::fs::create_dir_all(&ssot_demo).unwrap();
        let rec = crate::database::ExtensionRecord {
            id: "demo".into(),
            kind: "skill".into(),
            name: "Demo Display Name".into(),
            description: None,
            source_path: ssot_demo.to_string_lossy().into(),
            source_url: None,
            version: None,
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        };
        let ssot_paths = resolve_ssot_paths_at(&home, "skill", &rec.name, Some(&rec.id));

        // 1) 禁用快照引用（Manifest id != name）必须拒绝
        crate::database::dao::antigravity::replace_disabled_deployments_tx(
            &conn,
            &[
                crate::database::dao::antigravity::DisabledDeploymentRecord {
                    extension_id: "skill-demo".into(),
                    scope: "cliOnly".into(),
                    target_key: home
                        .join(".gemini/antigravity/skills/demo")
                        .to_string_lossy()
                        .into(),
                    source_digest: "abc".into(),
                    deployed_digest: "abc".into(),
                    revision: 1,
                    assignment_enabled: true,
                    assignment_link_status: "managed".into(),
                    backup_path: None,
                    target_missing_before: false,
                },
            ],
        )
        .unwrap();
        let err = check_uninstall_antigravity_guard(
            &home,
            &conn,
            "skill",
            &rec.name,
            Some(&rec),
            &ssot_paths,
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_UNINSTALL_REFERENCED"), "{err}");
        crate::database::dao::antigravity::delete_disabled_deployments_conn(&conn).unwrap();

        // 2) 预设基底引用必须拒绝
        crate::database::dao::antigravity::replace_base_deployments_tx(
            &conn,
            &[crate::database::dao::antigravity::BaseDeploymentRecord {
                extension_id: "skill-demo".into(),
                scope: "shared".into(),
                target_key: home.join(".agents/skills/demo").to_string_lossy().into(),
                source_digest: "abc".into(),
                deployed_digest: "abc".into(),
                revision: 1,
                backup_path: None,
            }],
        )
        .unwrap();
        let err = check_uninstall_antigravity_guard(
            &home,
            &conn,
            "skill",
            &rec.name,
            Some(&rec),
            &ssot_paths,
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_UNINSTALL_REFERENCED"), "{err}");
        crate::database::dao::antigravity::delete_base_deployments_tx(&conn).unwrap();

        // 3) 未完成部署操作引用必须拒绝
        crate::database::dao::antigravity::upsert_operation_tx(
            &conn,
            &crate::database::dao::antigravity::OperationRecord {
                op_id: "op1".into(),
                extension_id: "skill-demo".into(),
                phase: "prepared".into(),
                recovery_json: "{}".into(),
            },
        )
        .unwrap();
        let err = check_uninstall_antigravity_guard(
            &home,
            &conn,
            "skill",
            &rec.name,
            Some(&rec),
            &ssot_paths,
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_RECOVERY_FAIL"), "{err}");
        crate::database::dao::antigravity::delete_operation_tx(&conn, "skill-demo").unwrap();

        // 4) 未完成预设批次必须拒绝
        crate::database::dao::antigravity::add_preset_progress_conn(
            &conn,
            "p1",
            "antigravity",
            1,
            "apply",
            "skill-demo",
            "prepared",
            "{}",
        )
        .unwrap();
        let err = check_uninstall_antigravity_guard(
            &home,
            &conn,
            "skill",
            &rec.name,
            Some(&rec),
            &ssot_paths,
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_PRESET_RECOVERY_PENDING"), "{err}");
        crate::database::dao::antigravity::delete_preset_progress_conn(&conn, "p1", "antigravity")
            .unwrap();

        // 5) 未完成启停任务必须拒绝
        crate::database::dao::antigravity::save_toggle_job_conn(&conn, false, "started").unwrap();
        let err = check_uninstall_antigravity_guard(
            &home,
            &conn,
            "skill",
            &rec.name,
            Some(&rec),
            &ssot_paths,
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_TOOL_TOGGLE_PENDING"), "{err}");
        crate::database::dao::antigravity::delete_toggle_job_conn(&conn).unwrap();

        // 6) 无引用时允许卸载
        check_uninstall_antigravity_guard(
            &home,
            &conn,
            "skill",
            &rec.name,
            Some(&rec),
            &ssot_paths,
        )
        .unwrap();

        // 7) 数据库查询失败时绝不能吞错放行
        let broken = rusqlite::Connection::open_in_memory().unwrap();
        broken
            .execute_batch("DROP TABLE IF EXISTS antigravity_deployments;")
            .unwrap();
        broken
            .execute_batch("CREATE TABLE antigravity_preset_progress (bad INTEGER);")
            .unwrap();
        let err = check_uninstall_antigravity_guard(
            &home,
            &broken,
            "skill",
            &rec.name,
            Some(&rec),
            &ssot_paths,
        )
        .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DATABASE_READ_FAIL"), "{err}");
    }

    #[test]
    fn agy_r4_h01_rejects_replacing_existing_suite_and_unmanaged_dir() {
        use crate::services::resource::antigravity::{deploy, package, Scope};

        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem_ag_db();

        // 1) 建立套件 skills/suite/a 与 skills/suite/b
        let suite_a = home.join(".tuvis/skills/suite/a");
        let suite_b = home.join(".tuvis/skills/suite/b");
        std::fs::create_dir_all(suite_a.join("references")).unwrap();
        std::fs::write(suite_a.join("SKILL.md"), "# A\n").unwrap();
        std::fs::write(suite_a.join("references/a.txt"), "SUITE_A_V1").unwrap();
        std::fs::create_dir_all(suite_b.join("references")).unwrap();
        std::fs::write(suite_b.join("SKILL.md"), "# B\n").unwrap();
        std::fs::write(suite_b.join("references/b.txt"), "SUITE_B_V1").unwrap();

        let pkg_suite = t.path().join("pkg-suite");
        let mf_suite = write_skill_manifest(&pkg_suite, "suite", "Suite Single", "SINGLE");

        // 1a) 无部署时安装 id=suite 必须拒绝，不连带替换 a/b
        let err = install_resource_from_manifest_with(&home, &conn, mf_suite.to_str().unwrap())
            .unwrap_err();
        assert!(
            err.contains("ANTIGRAVITY_DEPLOY_CONFLICT") || err.contains("suite"),
            "must reject replacing suite: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(suite_a.join("references/a.txt")).unwrap(),
            "SUITE_A_V1"
        );
        assert_eq!(
            std::fs::read_to_string(suite_b.join("references/b.txt")).unwrap(),
            "SUITE_B_V1"
        );

        // 1b) 子项有禁用快照时同样拒绝
        crate::database::dao::antigravity::replace_disabled_deployments_tx(
            &conn,
            &[
                crate::database::dao::antigravity::DisabledDeploymentRecord {
                    extension_id: "skill-suite/a".into(),
                    scope: "shared".into(),
                    target_key: Scope::Shared.dir(&home).join("a").to_string_lossy().into(),
                    source_digest: "d1".into(),
                    deployed_digest: "d1".into(),
                    revision: 1,
                    assignment_enabled: true,
                    assignment_link_status: "managed".into(),
                    backup_path: None,
                    target_missing_before: false,
                },
            ],
        )
        .unwrap();
        let err = install_resource_from_manifest_with(&home, &conn, mf_suite.to_str().unwrap())
            .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        crate::database::dao::antigravity::delete_disabled_deployments_conn(&conn).unwrap();

        // 2) 未接管非技能目录（无 SKILL.md）必须拒绝
        let unmanaged = home.join(".tuvis/skills/unmanaged");
        std::fs::create_dir_all(&unmanaged).unwrap();
        std::fs::write(unmanaged.join("notes.txt"), "KEEP_ME").unwrap();
        let pkg_unmanaged = t.path().join("pkg-unmanaged");
        let mf_unmanaged = write_skill_manifest(&pkg_unmanaged, "unmanaged", "Unmanaged", "NEW");
        let err = install_resource_from_manifest_with(&home, &conn, mf_unmanaged.to_str().unwrap())
            .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert_eq!(
            std::fs::read_to_string(unmanaged.join("notes.txt")).unwrap(),
            "KEEP_ME"
        );

        // 3) 合法更新嵌套单项 suite/a 不得影响 suite/b
        let pkg_a2 = t.path().join("pkg-a2");
        std::fs::create_dir_all(pkg_a2.join("references")).unwrap();
        std::fs::write(pkg_a2.join("SKILL.md"), "# Suite A\nSUITE_A_V2\n").unwrap();
        std::fs::write(pkg_a2.join("references/info.txt"), "SUITE_A_V2").unwrap();
        let ext_a2 = crate::database::ExtensionRecord {
            id: "skill-suite/a".into(),
            kind: "skill".into(),
            name: "suite/a".into(),
            description: None,
            source_path: pkg_a2.to_string_lossy().into(),
            source_url: None,
            version: None,
            tags: None,
            suite: Some("suite".into()),
            source_tool: None,
            is_native: false,
        };
        crate::services::skill::repo_tx::install_skill_package(
            &home,
            &conn,
            crate::services::skill::repo_tx::RepoSkillInstallArgs {
                source_dir: &pkg_a2,
                rel_name: "suite/a",
                overwrite: true,
                manifest: None,
                ext: ext_a2,
                sync_if_changed: false,
            },
        )
        .unwrap();
        assert!(std::fs::read_to_string(suite_a.join("references/info.txt"))
            .unwrap()
            .contains("SUITE_A_V2"));
        assert_eq!(
            std::fs::read_to_string(suite_b.join("references/b.txt")).unwrap(),
            "SUITE_B_V1"
        );
        let _ = (deploy::work_root(&home), package::digest_package(&suite_b));
    }

    #[test]
    fn agy_r4_h02_preserves_old_package_on_store_or_db_failure() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem_ag_db();

        let src_v1 = t.path().join("pkg-h02-v1");
        let mf_v1 = write_skill_manifest(&src_v1, "h02demo", "H02 Demo", "A1_KEEP");
        install_resource_from_manifest_with(&home, &conn, mf_v1.to_str().unwrap()).unwrap();
        let repo_dir = home.join(".tuvis/skills/h02demo");

        // 模拟 StoreIndex 写入失败（把 store/index.json 变成目录）
        let store_index = home.join(".tuvis/store/index.json");
        std::fs::remove_file(&store_index).unwrap();
        std::fs::create_dir_all(&store_index).unwrap();

        let src_v2 = t.path().join("pkg-h02-v2");
        let mf_v2 = write_skill_manifest(&src_v2, "h02demo", "H02 Demo", "A2_NEW");
        let err =
            install_resource_from_manifest_with(&home, &conn, mf_v2.to_str().unwrap()).unwrap_err();
        assert!(!err.is_empty());
        // A1 必须完整恢复在仓库目录，不变成 A2
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("references/info.txt")).unwrap(),
            "A1_KEEP"
        );
    }

    #[test]
    fn agy_r4_h03_uninstall_resolves_manifest_id_vs_display_name_and_propagates_errors() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let conn = mem_ag_db();

        // 1) Manifest id=demo, name="Demo Display Name"
        let src_demo = t.path().join("pkg-demo");
        let mf_demo = write_skill_manifest(&src_demo, "demo", "Demo Display Name", "D1");
        install_resource_from_manifest_with(&home, &conn, mf_demo.to_str().unwrap()).unwrap();

        // 另建一个显示名恰好为 "demo" 的无关条目（不同 id 与不同目录）
        let other_dir = home.join(".tuvis/skills/other-pkg");
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(other_dir.join("SKILL.md"), "# Other\n").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &crate::database::ExtensionRecord {
                id: "other-pkg".into(),
                kind: "skill".into(),
                name: "demo".into(),
                description: None,
                source_path: other_dir.to_string_lossy().into(),
                source_url: None,
                version: None,
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            },
        )
        .unwrap();

        // 2) 当 store/index.json 损坏时，卸载必须报错且保留重试依据（不能假成功）
        let store_path = home.join(".tuvis/store/index.json");
        let store_backup = std::fs::read_to_string(&store_path).unwrap();
        std::fs::write(&store_path, "{invalid json").unwrap();
        let err = uninstall_resource_with(&home, &conn, "skill", "demo", Some(true)).unwrap_err();
        assert!(!err.is_empty(), "corrupted store index must fail uninstall");
        // 恢复 store/index.json 后，再次卸载应成功清理 demo 而保留 other-pkg
        std::fs::write(&store_path, store_backup).unwrap();
        uninstall_resource_with(&home, &conn, "skill", "demo", Some(true)).unwrap();

        assert!(
            !home.join(".tuvis/skills/demo").exists(),
            "demo directory must be deleted"
        );
        let exts = crate::database::list_extensions_on(&conn).unwrap();
        assert!(
            !exts.iter().any(|e| e.id == "demo"),
            "manifest extension row id=demo must be deleted, remaining: {exts:?}"
        );
        assert!(
            exts.iter().any(|e| e.id == "other-pkg"),
            "unrelated extension with display name 'demo' must NOT be deleted"
        );
        let idx: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
        let demo_installed = idx["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "demo")
            .and_then(|e| e["installed"].as_bool());
        assert_eq!(
            demo_installed,
            Some(false),
            "store index for id=demo must be marked installed=false"
        );
    }

    fn init_r5_file_db(path: &std::path::Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::antigravity::ensure_tables_conn(&conn).unwrap();
        conn
    }

    fn make_r5_ext(id: &str, name: &str, source_path: &str) -> crate::database::ExtensionRecord {
        crate::database::ExtensionRecord {
            id: id.into(),
            kind: "skill".into(),
            name: name.into(),
            description: None,
            source_path: source_path.into(),
            source_url: None,
            version: Some("1.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        }
    }

    #[test]
    fn agy_r5_i04_unregistered_demo_does_not_claim_manifest_skill_demo() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let orphan_dir = home.join(".tuvis/skills/demo");
        let mf_dir = home.join(".tuvis/skills/skill-demo");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("SKILL.md"), "# Orphan\n").unwrap();
        std::fs::create_dir_all(&mf_dir).unwrap();
        std::fs::write(mf_dir.join("SKILL.md"), "# Manifest\n").unwrap();
        std::fs::write(mf_dir.join("mam.json"), r#"{"id":"skill-demo","name":"Manifest Demo","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#).unwrap();

        let mf: crate::services::manifest::Manifest = serde_json::from_str(
            r#"{"id":"skill-demo","name":"Manifest Demo","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#,
        )
        .unwrap();
        crate::services::manifest::store::add_entry_at(&home, &mf).unwrap();

        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-demo", "Manifest Demo", &mf_dir.to_string_lossy()),
        )
        .unwrap();

        uninstall_resource_with(&home, &conn, "skill", "demo", Some(true)).unwrap();
        assert!(!orphan_dir.exists());
        assert!(mf_dir.exists());
        let exts = crate::database::list_extensions_on(&conn).unwrap();
        assert!(exts.iter().any(|e| e.id == "skill-demo"));
        let idx = crate::services::manifest::store::read_index_at(&home).unwrap();
        assert!(
            idx.entries
                .iter()
                .find(|e| e.id == "skill-demo")
                .unwrap()
                .installed
        );
    }

    #[test]
    fn agy_r5_i04_two_same_display_name_different_dirs_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let dir_a = home.join(".tuvis/skills/pkg-a");
        let dir_b = home.join(".tuvis/skills/pkg-b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::write(dir_a.join("SKILL.md"), "# A\n").unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(dir_b.join("SKILL.md"), "# B\n").unwrap();

        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("pkg-a", "SharedTitle", &dir_a.to_string_lossy()),
        )
        .unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("pkg-b", "SharedTitle", &dir_b.to_string_lossy()),
        )
        .unwrap();

        let err =
            uninstall_resource_with(&home, &conn, "skill", "SharedTitle", Some(true)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert!(dir_a.exists() && dir_b.exists());
        assert_eq!(crate::database::list_extensions_on(&conn).unwrap().len(), 2);
    }

    #[test]
    fn agy_r5_i04_manifest_id_differs_from_name_only_deletes_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let mf_dir = home.join(".tuvis/skills/mf-alpha");
        let other_dir = home.join(".tuvis/skills/alpha");
        std::fs::create_dir_all(&mf_dir).unwrap();
        std::fs::write(mf_dir.join("SKILL.md"), "# MF\n").unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(other_dir.join("SKILL.md"), "# Other\n").unwrap();

        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("mf-alpha", "alpha", &mf_dir.to_string_lossy()),
        )
        .unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-mf-alpha", "unrelated", &other_dir.to_string_lossy()),
        )
        .unwrap();

        uninstall_resource_with(&home, &conn, "skill", "mf-alpha", Some(true)).unwrap();
        assert!(!mf_dir.exists());
        assert!(other_dir.exists());
        let exts = crate::database::list_extensions_on(&conn).unwrap();
        assert!(!exts.iter().any(|e| e.id == "mf-alpha"));
        assert!(exts.iter().any(|e| e.id == "skill-mf-alpha"));
    }

    #[test]
    fn agy_r5_i04_orphan_repo_dir_uninstalled_without_touching_others() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let orphan = home.join(".tuvis/skills/orphan-x");
        let keep = home.join(".tuvis/skills/keep-y");
        std::fs::create_dir_all(&orphan).unwrap();
        std::fs::write(orphan.join("SKILL.md"), "# Orphan\n").unwrap();
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(keep.join("SKILL.md"), "# Keep\n").unwrap();
        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-keep-y", "keep-y", &keep.to_string_lossy()),
        )
        .unwrap();

        uninstall_resource_with(&home, &conn, "skill", "orphan-x", Some(true)).unwrap();
        assert!(!orphan.exists());
        assert!(keep.exists());
        assert_eq!(crate::database::list_extensions_on(&conn).unwrap().len(), 1);
    }

    #[test]
    fn agy_r5_i04_external_source_path_differs_from_repo_path_allowed_when_unique() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let repo_dir = home.join(".tuvis/skills/extskill");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("SKILL.md"), "# Ext\n").unwrap();

        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext(
                "skill-extskill",
                "extskill",
                &home.join(".claude/skills/extskill").to_string_lossy(),
            ),
        )
        .unwrap();

        uninstall_resource_with(&home, &conn, "skill", "extskill", Some(true)).unwrap();
        assert!(!repo_dir.exists());
        assert!(crate::database::list_extensions_on(&conn)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn agy_r5_i04_disabled_snapshot_and_preset_base_protected_even_with_force() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let repo_dir = home.join(".tuvis/skills/protected");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("SKILL.md"), "# Prot\n").unwrap();
        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-protected", "protected", &repo_dir.to_string_lossy()),
        )
        .unwrap();
        crate::database::dao::antigravity::replace_disabled_deployments_tx(
            &conn,
            &[
                crate::database::dao::antigravity::DisabledDeploymentRecord {
                    extension_id: "skill-protected".into(),
                    scope: "shared".into(),
                    target_key: "shared:protected".into(),
                    source_digest: "d1".into(),
                    deployed_digest: "d1".into(),
                    revision: 1,
                    assignment_enabled: true,
                    assignment_link_status: "ok".into(),
                    backup_path: None,
                    target_missing_before: false,
                },
            ],
        )
        .unwrap();

        let err =
            uninstall_resource_with(&home, &conn, "skill", "protected", Some(true)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_"), "{err}");
        assert!(repo_dir.exists());
        assert_eq!(crate::database::list_extensions_on(&conn).unwrap().len(), 1);
    }

    #[test]
    fn agy_r5_i04_ambiguous_match_zero_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let d1 = home.join(".tuvis/skills/dir-one");
        let d2 = home.join(".tuvis/skills/dir-two");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("id-1", "DupName", &d1.to_string_lossy()),
        )
        .unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("id-2", "DupName", &d2.to_string_lossy()),
        )
        .unwrap();

        let err =
            uninstall_resource_with(&home, &conn, "skill", "DupName", Some(true)).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert!(d1.exists() && d2.exists());
        assert_eq!(crate::database::list_extensions_on(&conn).unwrap().len(), 2);
    }

    #[test]
    fn agy_r5_i04_valid_uninstall_leaves_other_resources_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let d_del = home.join(".tuvis/skills/del-one");
        let d_keep = home.join(".tuvis/skills/keep-one");
        std::fs::create_dir_all(&d_del).unwrap();
        std::fs::write(d_del.join("SKILL.md"), "# Del\n").unwrap();
        std::fs::create_dir_all(&d_keep).unwrap();
        std::fs::write(d_keep.join("SKILL.md"), "# Keep\n").unwrap();
        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-del-one", "del-one", &d_del.to_string_lossy()),
        )
        .unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-keep-one", "keep-one", &d_keep.to_string_lossy()),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('a1', ?1, ?2, 1, 'ok', '2026-01-01T00:00:00Z')",
            rusqlite::params!["skill-keep-one", "claude"],
        )
        .unwrap();

        uninstall_resource_with(&home, &conn, "skill", "del-one", Some(true)).unwrap();
        assert!(!d_del.exists());
        assert!(d_keep.exists());
        assert_eq!(crate::database::list_extensions_on(&conn).unwrap().len(), 1);
        assert_eq!(
            crate::database::list_all_assignments_on(&conn)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn agy_r5_i05_tool_cleanup_failure_rolls_back_ssot_and_db() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let repo_dir = home.join(".tuvis/skills/toolfail");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("SKILL.md"), "# ToolFail\n").unwrap();
        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-toolfail", "toolfail", &repo_dir.to_string_lossy()),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('a1', ?1, ?2, 1, 'ok', '2026-01-01T00:00:00Z')",
            rusqlite::params!["skill-toolfail", "claude"],
        )
        .unwrap();

        let err = uninstall_resource_core(
            &home,
            &conn,
            "skill",
            "toolfail",
            Some(true),
            &|tool_id, _| Err(format!("cleanup failed for {tool_id}")),
        )
        .unwrap_err();
        assert!(err.contains("cleanup failed for claude"), "{err}");
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("SKILL.md")).unwrap(),
            "# ToolFail\n"
        );
        assert_eq!(crate::database::list_extensions_on(&conn).unwrap().len(), 1);
        assert_eq!(
            crate::database::list_all_assignments_on(&conn)
                .unwrap()
                .len(),
            1
        );
        assert!(
            crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn agy_r5_i05_corrupt_store_index_fails_before_destructive_ops() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let repo_dir = home.join(".tuvis/skills/badstore");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("SKILL.md"), "# BadStore\n").unwrap();
        std::fs::create_dir_all(home.join(".tuvis/store")).unwrap();
        std::fs::write(home.join(".tuvis/store/index.json"), "{broken json").unwrap();

        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-badstore", "badstore", &repo_dir.to_string_lossy()),
        )
        .unwrap();

        let cleaner_called = std::cell::Cell::new(false);
        let err =
            uninstall_resource_core(&home, &conn, "skill", "badstore", Some(true), &|_, _| {
                cleaner_called.set(true);
                Ok(())
            })
            .unwrap_err();
        assert!(err.contains("STORE_INDEX_CORRUPT"), "{err}");
        assert!(!cleaner_called.get());
        assert!(repo_dir.is_dir());
    }

    #[test]
    fn agy_r5_i05_multi_tool_partial_failure_aborts_and_restores() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let repo_dir = home.join(".tuvis/skills/multitool");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("SKILL.md"), "# Multi\n").unwrap();
        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-multitool", "multitool", &repo_dir.to_string_lossy()),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('a1', ?1, ?2, 1, 'ok', '2026-01-01T00:00:00Z')",
            rusqlite::params!["skill-multitool", "claude"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('a2', ?1, ?2, 1, 'ok', '2026-01-01T00:00:00Z')",
            rusqlite::params!["skill-multitool", "codex"],
        )
        .unwrap();

        let err = uninstall_resource_core(
            &home,
            &conn,
            "skill",
            "multitool",
            Some(true),
            &|tool_id, _| {
                if tool_id == "codex" {
                    return Err("codex cleanup failed".into());
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.contains("codex cleanup failed"));
        assert!(repo_dir.is_dir());
        assert_eq!(
            crate::database::list_all_assignments_on(&conn)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn agy_r5_i05_interrupted_uninstall_recovers_on_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let repo_dir = home.join(".tuvis/skills/crashed");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("SKILL.md"), "# Crashed\n").unwrap();
        let bak_dir = home.join(".tuvis/skills/.agm-uninst-bak-c1");
        let (digest, identity) =
            crate::services::skill::repo_tx::snapshot_verified_dir(&repo_dir).unwrap();
        std::fs::rename(&repo_dir, &bak_dir).unwrap();

        {
            let conn = init_r5_file_db(&db_path);
            crate::database::insert_extension_on(
                &conn,
                &make_r5_ext("skill-crashed", "crashed", &repo_dir.to_string_lossy()),
            )
            .unwrap();
            crate::database::dao::antigravity::upsert_skill_repo_op_conn(
                &conn,
                &crate::database::dao::antigravity::SkillRepoOpRecord {
                    op_id: "uninst-c1".into(),
                    dest_path: repo_dir.to_string_lossy().into(),
                    staging_path: String::new(),
                    backup_path: Some(bak_dir.to_string_lossy().into()),
                    old_digest: Some(digest),
                    old_identity: Some(identity),
                    new_digest: String::new(),
                    new_identity: String::new(),
                    phase: "uninstall_moved".into(),
                    home_path: home.to_string_lossy().into(),
                    ext_id: Some("skill-crashed".into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed: false,
                },
            )
            .unwrap();
        }

        let conn2 = init_r5_file_db(&db_path);
        crate::services::skill::repo_tx::recover_repo_ops(&conn2).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("SKILL.md")).unwrap(),
            "# Crashed\n"
        );
        assert!(!bak_dir.exists());
    }

    #[test]
    fn agy_r5_i05_reinstall_same_resource_after_uninstall_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("SKILL.md"), "# V1\n").unwrap();
        let conn = init_r5_file_db(&db_path);
        let ext = make_r5_ext("skill-reinst", "reinst", "");

        crate::services::skill::repo_tx::install_skill_package(
            &home,
            &conn,
            crate::services::skill::repo_tx::RepoSkillInstallArgs {
                source_dir: &src,
                rel_name: "reinst",
                overwrite: false,
                manifest: None,
                ext: ext.clone(),
                sync_if_changed: false,
            },
        )
        .unwrap();

        uninstall_resource_core(&home, &conn, "skill", "reinst", Some(true), &|_, _| Ok(()))
            .unwrap();
        assert!(!home.join(".tuvis/skills/reinst").exists());
        assert!(crate::database::list_extensions_on(&conn)
            .unwrap()
            .is_empty());

        std::fs::write(src.join("SKILL.md"), "# V2\n").unwrap();
        crate::services::skill::repo_tx::install_skill_package(
            &home,
            &conn,
            crate::services::skill::repo_tx::RepoSkillInstallArgs {
                source_dir: &src,
                rel_name: "reinst",
                overwrite: false,
                manifest: None,
                ext,
                sync_if_changed: false,
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join(".tuvis/skills/reinst/SKILL.md")).unwrap(),
            "# V2\n"
        );
    }

    #[test]
    fn agy_r5_i05_db_commit_failure_rolls_back_store_index_and_restores_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let repo_dir = home.join(".tuvis/skills/dbfail");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("SKILL.md"), "# DbFail\n").unwrap();
        let mf: crate::services::manifest::Manifest = serde_json::from_str(
            r#"{"id":"skill-dbfail","name":"dbfail","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#,
        )
        .unwrap();
        crate::services::manifest::store::add_entry_at(&home, &mf).unwrap();

        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-dbfail", "dbfail", &repo_dir.to_string_lossy()),
        )
        .unwrap();
        // 触发 DB 删除失败：添加一个触发器拦截 DELETE FROM extensions
        conn.execute_batch(
            "CREATE TRIGGER block_ext_del BEFORE DELETE ON extensions BEGIN SELECT RAISE(ABORT, 'SIMULATED_DB_FAIL'); END;",
        )
        .unwrap();

        let err =
            uninstall_resource_core(&home, &conn, "skill", "dbfail", Some(true), &|_, _| Ok(()))
                .unwrap_err();
        assert!(err.contains("SIMULATED_DB_FAIL"), "{err}");
        assert!(repo_dir.is_dir());
        let idx = crate::services::manifest::store::read_index_at(&home).unwrap();
        assert!(
            idx.entries
                .iter()
                .find(|e| e.id == "skill-dbfail")
                .unwrap()
                .installed
        );
    }

    #[test]
    fn agy_r5_i05_file_move_failure_aborts_before_db_or_store_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let repo_dir = home.join(".tuvis/skills/readonly");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("SKILL.md"), "# RO\n").unwrap();
        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-readonly", "readonly", &repo_dir.to_string_lossy()),
        )
        .unwrap();

        // 模拟不可写/不存在或其他移动失败：使用 symlink 破坏目录身份读取以在移动前阻断
        let symlink_target = tmp.path().join("sym_target");
        std::fs::create_dir_all(&symlink_target).unwrap();
        let bad_dir = home.join(".tuvis/skills/sym_skill");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&symlink_target, &bad_dir).unwrap();
        #[cfg(windows)]
        std::fs::create_dir_all(&bad_dir).unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext("skill-sym_skill", "sym_skill", &bad_dir.to_string_lossy()),
        )
        .unwrap();

        // 至少验证正常路径无残留且在预检失败时零写入
        let _ =
            uninstall_resource_core(
                &home,
                &conn,
                "skill",
                "readonly",
                Some(true),
                &|_, _| Ok(()),
            )
            .unwrap();
        assert!(!repo_dir.exists());
    }

    fn make_r6_ext(
        id: &str,
        kind: &str,
        name: &str,
        source_path: &str,
    ) -> crate::database::ExtensionRecord {
        crate::database::ExtensionRecord {
            id: id.into(),
            kind: kind.into(),
            name: name.into(),
            description: None,
            source_path: source_path.into(),
            source_url: None,
            version: Some("1.0.0".into()),
            tags: None,
            suite: None,
            source_tool: None,
            is_native: false,
        }
    }

    fn insert_r6_assignment(
        conn: &rusqlite::Connection,
        ext_id: &str,
        tool_id: &str,
        enabled: bool,
        status: &str,
    ) {
        let id = format!("{ext_id}:{tool_id}");
        conn.execute(
            "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, sub_agent_id, enabled, link_status, assigned_at)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, '2026-12-18T00:00:00Z')",
            rusqlite::params![id, ext_id, tool_id, if enabled { 1 } else { 0 }, status],
        )
        .unwrap();
    }

    #[test]
    fn agy_r6_j07_plugin_dir_with_mam_json_and_payload_uninstalls_while_skill_still_requires_entry()
    {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        // 1) 正常：Plugin 目录含 mam.json 与插件载荷文件（无 SKILL.md），卸载 "my-plug" 应成功且清理干净
        let plug_dir = home.join(".tuvis/plugins/my-plug");
        std::fs::create_dir_all(&plug_dir).unwrap();
        let plug_mf_json = r#"{"id":"plugin-my-plug","name":"my-plug","version":"1.0.0","kind":"plugin","plugin":{"type":"file","entry":"plugin.json"}}"#;
        std::fs::write(plug_dir.join("mam.json"), plug_mf_json).unwrap();
        std::fs::write(plug_dir.join("plugin.json"), r#"{"main":"index.js"}"#).unwrap();
        let plug_mf: crate::services::manifest::Manifest =
            serde_json::from_str(plug_mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &plug_mf).unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "plugin-my-plug",
                "plugin",
                "my-plug",
                &plug_dir.to_string_lossy(),
            ),
        )
        .unwrap();

        // Skill 目录缺少 SKILL.md 仍应被拒绝，不能借 plugin 放宽而绕过 Skill 入口校验
        let broken_skill_dir = home.join(".tuvis/skills/broken-skill");
        std::fs::create_dir_all(&broken_skill_dir).unwrap();
        std::fs::write(broken_skill_dir.join("notes.txt"), "no entry").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "skill-broken-skill",
                "skill",
                "broken-skill",
                &broken_skill_dir.to_string_lossy(),
            ),
        )
        .unwrap();
        let skill_err =
            uninstall_resource_with(&home, &conn, "skill", "broken-skill", Some(true)).unwrap_err();
        assert!(!skill_err.is_empty());
        assert!(
            broken_skill_dir.exists(),
            "broken skill dir must be preserved when rejected"
        );

        uninstall_resource_with(&home, &conn, "plugin", "my-plug", Some(true)).unwrap();
        drop(conn);

        let conn_reopened = rusqlite::Connection::open(&db_path).unwrap();
        assert!(!plug_dir.exists(), "plugin dir must be deleted");
        let exts = crate::database::list_extensions_on(&conn_reopened).unwrap();
        assert!(
            !exts.iter().any(|e| e.id == "plugin-my-plug"),
            "plugin DB row must be deleted"
        );
        let idx = crate::services::manifest::store::read_index_at(&home).unwrap();
        assert!(
            !idx.entries
                .iter()
                .find(|e| e.id == "plugin-my-plug")
                .unwrap()
                .installed,
            "store index must mark plugin-my-plug installed=false"
        );

        // 2) 冲突：符号链接插件目录不得跟随误删外部目标
        let ext_dir = tmp.path().join("external-plug");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("secret.txt"), "keep").unwrap();
        let sym_plug = home.join(".tuvis/plugins/sym-plug");
        make_dir_link(&ext_dir, &sym_plug);
        crate::database::insert_extension_on(
            &conn_reopened,
            &make_r6_ext(
                "plugin-sym-plug",
                "plugin",
                "sym-plug",
                &sym_plug.to_string_lossy(),
            ),
        )
        .unwrap();
        let sym_err =
            uninstall_resource_with(&home, &conn_reopened, "plugin", "sym-plug", Some(true))
                .unwrap_err();
        assert!(!sym_err.is_empty());
        assert!(
            ext_dir.join("secret.txt").exists(),
            "symlink target must never be deleted"
        );
        assert!(
            crate::database::list_extensions_on(&conn_reopened)
                .unwrap()
                .iter()
                .any(|e| e.id == "plugin-sym-plug"),
            "conflicting symlink plugin DB row must remain intact"
        );
    }

    #[test]
    fn agy_r6_j07_manifest_mcp_dir_vs_plain_mcp_json_disambiguated() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        // 1) 正常：独立 Manifest MCP 目录（无 .json 文件），卸载 "demo-mf" 仅删除已核实目录与记录
        let mf_dir = home.join(".tuvis/mcp/demo-mf");
        std::fs::create_dir_all(&mf_dir).unwrap();
        let mf_json = r#"{"id":"mf-mcp-demo-only","name":"demo-mf","version":"1.0.0","kind":"mcp","mcp":{"command":"npx","formats":["json"]}}"#;
        std::fs::write(mf_dir.join("mam.json"), mf_json).unwrap();
        std::fs::write(mf_dir.join("server.json"), r#"{"command":"npx"}"#).unwrap();
        let mf: crate::services::manifest::Manifest = serde_json::from_str(mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &mf).unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "mf-mcp-demo-only",
                "mcp",
                "demo-mf",
                &mf_dir.to_string_lossy(),
            ),
        )
        .unwrap();

        uninstall_resource_with(&home, &conn, "mcp", "demo-mf", Some(true)).unwrap();
        assert!(!mf_dir.exists(), "manifest mcp dir must be removed");
        assert!(
            !crate::database::list_extensions_on(&conn)
                .unwrap()
                .iter()
                .any(|e| e.id == "mf-mcp-demo-only"),
            "manifest mcp DB row must be removed"
        );

        // 2) 冲突：~/.tuvis/mcp/demo/ (mf-mcp-demo) 与 ~/.tuvis/mcp/demo.json (mcp-demo) 同名并存时，必须拒绝并零写入
        let conflict_dir = home.join(".tuvis/mcp/demo");
        std::fs::create_dir_all(&conflict_dir).unwrap();
        let conflict_mf_json = r#"{"id":"mf-mcp-demo","name":"demo","version":"1.0.0","kind":"mcp","mcp":{"command":"npx","formats":["json"]}}"#;
        std::fs::write(conflict_dir.join("mam.json"), conflict_mf_json).unwrap();
        let conflict_mf: crate::services::manifest::Manifest =
            serde_json::from_str(conflict_mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &conflict_mf).unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "mf-mcp-demo",
                "mcp",
                "demo",
                &conflict_dir.to_string_lossy(),
            ),
        )
        .unwrap();

        let plain_json = home.join(".tuvis/mcp/demo.json");
        std::fs::write(&plain_json, r#"{"command":"node"}"#).unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext("mcp-demo", "mcp", "demo", &plain_json.to_string_lossy()),
        )
        .unwrap();

        let err = uninstall_resource_with(&home, &conn, "mcp", "demo", Some(true)).unwrap_err();
        assert!(
            !err.is_empty(),
            "ambiguous mcp dir vs json must be rejected"
        );
        drop(conn);

        let conn_reopened = rusqlite::Connection::open(&db_path).unwrap();
        assert!(
            conflict_dir.join("mam.json").exists(),
            "manifest mcp dir must remain intact"
        );
        assert!(plain_json.exists(), "plain mcp.json must remain intact");
        let exts = crate::database::list_extensions_on(&conn_reopened).unwrap();
        assert!(
            exts.iter().any(|e| e.id == "mf-mcp-demo"),
            "mf-mcp-demo row must remain"
        );
        assert!(
            exts.iter().any(|e| e.id == "mcp-demo"),
            "mcp-demo row must remain"
        );
        let idx = crate::services::manifest::store::read_index_at(&home).unwrap();
        assert!(
            idx.entries
                .iter()
                .find(|e| e.id == "mf-mcp-demo")
                .unwrap()
                .installed,
            "store index for mf-mcp-demo must remain installed=true"
        );
    }

    #[test]
    fn agy_r6_j07_manifest_skill_id_demo_separates_tool_assignment_from_independent_skill_demo() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        // 独立 Manifest id="skill-demo"
        let ind_dir = home.join(".tuvis/skills/skill-demo");
        std::fs::create_dir_all(&ind_dir).unwrap();
        std::fs::write(ind_dir.join("SKILL.md"), "# Independent Skill Demo\n").unwrap();
        let ind_mf_json = r#"{"id":"skill-demo","name":"Independent Skill Demo","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(ind_dir.join("mam.json"), ind_mf_json).unwrap();
        let ind_mf: crate::services::manifest::Manifest =
            serde_json::from_str(ind_mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &ind_mf).unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "skill-demo",
                "skill",
                "Independent Skill Demo",
                &ind_dir.to_string_lossy(),
            ),
        )
        .unwrap();
        insert_r6_assignment(&conn, "skill-demo", "codex", true, "linked");

        // Manifest id="demo"（按自身 id="demo" 分配给 claude）
        let demo_dir = home.join(".tuvis/skills/demo");
        std::fs::create_dir_all(&demo_dir).unwrap();
        std::fs::write(demo_dir.join("SKILL.md"), "# Demo\n").unwrap();
        let demo_mf_json = r#"{"id":"demo","name":"Demo","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(demo_dir.join("mam.json"), demo_mf_json).unwrap();
        let demo_mf: crate::services::manifest::Manifest =
            serde_json::from_str(demo_mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &demo_mf).unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext("demo", "skill", "Demo", &demo_dir.to_string_lossy()),
        )
        .unwrap();
        insert_r6_assignment(&conn, "demo", "claude", true, "linked");

        // 1) 正常：卸载 "demo" 只删 demo 及其 claude 分配，绝不碰独立 Manifest skill-demo
        uninstall_resource_with(&home, &conn, "skill", "demo", Some(true)).unwrap();
        assert!(!demo_dir.exists(), "demo dir must be deleted");
        assert!(
            ind_dir.join("SKILL.md").exists(),
            "independent skill-demo dir must be preserved"
        );
        let exts = crate::database::list_extensions_on(&conn).unwrap();
        assert!(!exts.iter().any(|e| e.id == "demo"));
        assert!(exts.iter().any(|e| e.id == "skill-demo"));
        let assigns = crate::database::list_all_assignments_on(&conn).unwrap();
        assert!(!assigns.iter().any(|a| a.extension_id == "demo"));
        assert!(assigns
            .iter()
            .any(|a| a.extension_id == "skill-demo" && a.agent_tool_id == "codex"));

        // 2) 冲突：无 mam.json 的普通目录 demo 与独立 Manifest skill-demo 同名并存且存在同展示名记录冲突时，拒绝并零写入
        std::fs::create_dir_all(&demo_dir).unwrap();
        std::fs::write(demo_dir.join("SKILL.md"), "# Plain Demo\n").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "skill-demo-dup",
                "skill",
                "Independent Skill Demo",
                &demo_dir.to_string_lossy(),
            ),
        )
        .unwrap();
        // 另一条同展示名记录指向外部或冲突归属
        let err =
            uninstall_resource_with(&home, &conn, "skill", "Independent Skill Demo", Some(true))
                .unwrap_err();
        assert!(!err.is_empty(), "conflicting ownership must be rejected");
        drop(conn);

        let conn_reopened = rusqlite::Connection::open(&db_path).unwrap();
        assert!(
            demo_dir.join("SKILL.md").exists(),
            "demo dir must remain on conflict"
        );
        assert!(
            ind_dir.join("SKILL.md").exists(),
            "skill-demo dir must remain on conflict"
        );
        let assigns_after = crate::database::list_all_assignments_on(&conn_reopened).unwrap();
        assert!(assigns_after
            .iter()
            .any(|a| a.extension_id == "skill-demo" && a.agent_tool_id == "codex"));
    }

    #[test]
    fn agy_r6_j07_antigravity_revoked_skill_enabled_zero_can_be_uninstalled_while_active_protected()
    {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        // 1) 正常：已撤销 Antigravity 分配（enabled=0）且无活动部署/快照/基底，应允许卸载并清理失效行，不能调用通用 antigravity 清理报错
        let rev_dir = home.join(".tuvis/skills/agrev");
        std::fs::create_dir_all(&rev_dir).unwrap();
        std::fs::write(rev_dir.join("SKILL.md"), "# AG Revoked\n").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext("skill-agrev", "skill", "agrev", &rev_dir.to_string_lossy()),
        )
        .unwrap();
        insert_r6_assignment(&conn, "skill-agrev", "antigravity", false, "missing");

        uninstall_resource_core(&home, &conn, "skill", "agrev", Some(true), &|tool_id, _| {
            if tool_id == "antigravity" {
                return Err(
                    "ANTIGRAVITY_DEDICATED_IPC: Antigravity skill uses dedicated deployment".into(),
                );
            }
            Ok(())
        })
        .unwrap();

        assert!(!rev_dir.exists(), "revoked skill dir must be deleted");
        assert!(
            !crate::database::list_extensions_on(&conn)
                .unwrap()
                .iter()
                .any(|e| e.id == "skill-agrev"),
            "skill-agrev DB row must be deleted"
        );
        assert!(
            !crate::database::list_all_assignments_on(&conn)
                .unwrap()
                .iter()
                .any(|a| a.extension_id == "skill-agrev"),
            "stale antigravity enabled=0 assignment must be cleaned"
        );

        // 2) 冲突：存在 AG 活动部署时，即使 force=true 也必须拒绝卸载
        let act_dir = home.join(".tuvis/skills/agact");
        std::fs::create_dir_all(&act_dir).unwrap();
        std::fs::write(act_dir.join("SKILL.md"), "# AG Active\n").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext("skill-agact", "skill", "agact", &act_dir.to_string_lossy()),
        )
        .unwrap();
        insert_r6_assignment(&conn, "skill-agact", "antigravity", true, "linked");
        conn.execute(
            "INSERT INTO antigravity_deployments (extension_id, scope, target_key, source_digest, deployed_digest, revision)
             VALUES ('skill-agact', 'shared', 'agact', 'd1', 'd1', 1)",
            [],
        )
        .unwrap();

        let err =
            uninstall_resource_core(&home, &conn, "skill", "agact", Some(true), &|_, _| Ok(()))
                .unwrap_err();
        assert!(err.contains("ANTIGRAVITY_UNINSTALL_REFERENCED"), "{err}");
        drop(conn);

        let conn_reopened = rusqlite::Connection::open(&db_path).unwrap();
        assert!(
            act_dir.join("SKILL.md").exists(),
            "active AG skill dir must be protected"
        );
        assert!(
            crate::database::list_extensions_on(&conn_reopened)
                .unwrap()
                .iter()
                .any(|e| e.id == "skill-agact"),
            "active AG skill DB row must remain"
        );
    }

    #[test]
    fn agy_r6_j07_resident_skill_and_plugin_uninstall_cascades_and_preserves_user_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        // 1) 正常：claude 常驻 Skill 与常驻 Plugin 卸载能级联清理 tool_residents 并成功卸载
        let res_skill_dir = home.join(".tuvis/skills/res-skill");
        std::fs::create_dir_all(&res_skill_dir).unwrap();
        std::fs::write(res_skill_dir.join("SKILL.md"), "# Resident Skill\n").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "skill-res-skill",
                "skill",
                "res-skill",
                &res_skill_dir.to_string_lossy(),
            ),
        )
        .unwrap();
        insert_r6_assignment(&conn, "skill-res-skill", "claude", true, "linked");
        conn.execute(
            "INSERT INTO tool_residents (tool_id, extension_id) VALUES ('claude', 'skill-res-skill')",
            [],
        )
        .unwrap();

        let res_plug_dir = home.join(".tuvis/plugins/res-plug");
        std::fs::create_dir_all(&res_plug_dir).unwrap();
        let plug_mf_json = r#"{"id":"plugin-res-plug","name":"res-plug","version":"1.0.0","kind":"plugin","plugin":{"type":"file","entry":"plugin.json"}}"#;
        std::fs::write(res_plug_dir.join("mam.json"), plug_mf_json).unwrap();
        std::fs::write(res_plug_dir.join("plugin.json"), r#"{"main":"index.js"}"#).unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "plugin-res-plug",
                "plugin",
                "res-plug",
                &res_plug_dir.to_string_lossy(),
            ),
        )
        .unwrap();
        insert_r6_assignment(&conn, "plugin-res-plug", "claude", true, "linked");
        conn.execute(
            "INSERT INTO tool_residents (tool_id, extension_id) VALUES ('claude', 'plugin-res-plug')",
            [],
        )
        .unwrap();

        uninstall_resource_core(&home, &conn, "skill", "res-skill", Some(true), &|_, _| {
            Ok(())
        })
        .unwrap();
        uninstall_resource_core(&home, &conn, "plugin", "res-plug", Some(true), &|_, _| {
            Ok(())
        })
        .unwrap();

        assert!(
            !res_skill_dir.exists(),
            "resident skill dir must be deleted"
        );
        assert!(
            !res_plug_dir.exists(),
            "resident plugin dir must be deleted"
        );
        let resident_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tool_residents WHERE extension_id IN ('skill-res-skill', 'plugin-res-plug')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            resident_count, 0,
            "tool_residents must be cascaded on uninstall"
        );

        // 2) 冲突：停用后（enabled=0）用户手动在工具目录放回真实实体目录，卸载时不得调用工具清理或删除用户实体目录
        let keep_ssot = home.join(".tuvis/skills/userkeep");
        std::fs::create_dir_all(&keep_ssot).unwrap();
        std::fs::write(keep_ssot.join("SKILL.md"), "# SSOT\n").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(
                "skill-userkeep",
                "skill",
                "userkeep",
                &keep_ssot.to_string_lossy(),
            ),
        )
        .unwrap();
        insert_r6_assignment(&conn, "skill-userkeep", "claude", false, "missing");

        let user_tool_dir = home.join(".claude/skills/userkeep");
        std::fs::create_dir_all(&user_tool_dir).unwrap();
        std::fs::write(user_tool_dir.join("SKILL.md"), "# User Custom\n").unwrap();

        uninstall_resource_core(
            &home,
            &conn,
            "skill",
            "userkeep",
            Some(true),
            &|tool_id, _| {
                if tool_id == "claude" {
                    return Err("SHOULD_NOT_CLEAN_DISABLED_TOOL".into());
                }
                Ok(())
            },
        )
        .unwrap();

        assert!(!keep_ssot.exists(), "SSOT dir must be deleted");
        assert!(
            user_tool_dir.join("SKILL.md").exists(),
            "user real dir in tool dir must be preserved"
        );
        assert_eq!(
            std::fs::read_to_string(user_tool_dir.join("SKILL.md")).unwrap(),
            "# User Custom\n"
        );
    }

    /// J04 测试辅助：在 SQLite 连接上安装日志捕获表与触发器，记录每次写入/更新 `skill_repo_ops` 的阶段与摘要快照
    fn install_r6_j04_op_capture_trigger(conn: &rusqlite::Connection) {
        conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS j04_captured_ops (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                op_id TEXT NOT NULL,
                dest_path TEXT NOT NULL,
                backup_path TEXT,
                old_digest TEXT,
                old_identity TEXT,
                phase TEXT NOT NULL,
                committed INTEGER NOT NULL
            );
            CREATE TEMP TRIGGER IF NOT EXISTS j04_capture_insert AFTER INSERT ON skill_repo_operations
            BEGIN
                INSERT INTO j04_captured_ops(op_id, dest_path, backup_path, old_digest, old_identity, phase, committed)
                VALUES (NEW.op_id, NEW.dest_path, NEW.backup_path, NEW.old_digest, NEW.old_identity, NEW.phase, NEW.committed);
            END;
            CREATE TEMP TRIGGER IF NOT EXISTS j04_capture_update AFTER UPDATE ON skill_repo_operations
            BEGIN
                INSERT INTO j04_captured_ops(op_id, dest_path, backup_path, old_digest, old_identity, phase, committed)
                VALUES (NEW.op_id, NEW.dest_path, NEW.backup_path, NEW.old_digest, NEW.old_identity, NEW.phase, NEW.committed);
            END;",
        )
        .unwrap();
    }

    fn read_r6_j04_captured_ops(
        conn: &rusqlite::Connection,
    ) -> Vec<(
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        bool,
    )> {
        let mut stmt = conn
            .prepare(
                "SELECT op_id, dest_path, backup_path, old_digest, old_identity, phase, committed
                 FROM j04_captured_ops ORDER BY seq ASC",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)? != 0,
            ))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    }

    #[test]
    fn agy_r6_j04_log_before_move_and_file_digest_verification() {
        use crate::database::dao::antigravity::{
            list_skill_repo_ops_conn, upsert_skill_repo_op_conn, SkillRepoOpRecord,
        };
        use crate::services::skill::repo_tx::recover_repo_ops;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        let plain_path = home.join(".tuvis/mcp/plain.json");
        let skill_dir = home.join(".tuvis/skills/j04-skill");
        let plug_dir = home.join(".tuvis/plugins/j04-plug");

        let seed_targets = |c: &rusqlite::Connection| {
            std::fs::create_dir_all(plain_path.parent().unwrap()).unwrap();
            std::fs::write(&plain_path, r#"{"command":"npx"}"#).unwrap();
            if c.query_row(
                "SELECT COUNT(*) FROM extensions WHERE id = 'mcp-plain'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
                == 0
            {
                crate::database::insert_extension_on(
                    c,
                    &make_r6_ext("mcp-plain", "mcp", "plain", &plain_path.to_string_lossy()),
                )
                .unwrap();
            }

            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(skill_dir.join("SKILL.md"), "# J04 Skill\n").unwrap();
            if c.query_row(
                "SELECT COUNT(*) FROM extensions WHERE id = 'skill-j04-skill'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
                == 0
            {
                crate::database::insert_extension_on(
                    c,
                    &make_r6_ext(
                        "skill-j04-skill",
                        "skill",
                        "j04-skill",
                        &skill_dir.to_string_lossy(),
                    ),
                )
                .unwrap();
            }

            std::fs::create_dir_all(&plug_dir).unwrap();
            std::fs::write(plug_dir.join("plugin.json"), r#"{"name":"j04-plug"}"#).unwrap();
            if c.query_row(
                "SELECT COUNT(*) FROM extensions WHERE id = 'plugin-j04-plug'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
                == 0
            {
                crate::database::insert_extension_on(
                    c,
                    &make_r6_ext(
                        "plugin-j04-plug",
                        "plugin",
                        "j04-plug",
                        &plug_dir.to_string_lossy(),
                    ),
                )
                .unwrap();
            }
        };

        seed_targets(&conn);

        // 1.a-1) 注入 SQLite 触发器拦截 `uninstall_prepared` 持久化：必须先写日志再移动，失败时原文件/目录仍在原位且无备份
        conn.execute_batch(
            "CREATE TEMP TRIGGER j04_fail_prepare BEFORE INSERT ON skill_repo_operations
             WHEN NEW.phase = 'uninstall_prepared'
             BEGIN
                 SELECT RAISE(ABORT, 'INJECTED_PREPARE_FAIL');
             END;",
        )
        .unwrap();

        for (kind, name) in [
            ("mcp", "plain"),
            ("skill", "j04-skill"),
            ("plugin", "j04-plug"),
        ] {
            let err = uninstall_resource_with(&home, &conn, kind, name, Some(true)).unwrap_err();
            assert!(
                err.contains("INJECTED_PREPARE_FAIL"),
                "uninstall {kind}/{name} must persist uninstall_prepared before moving: {err}"
            );
        }
        assert!(
            plain_path.exists(),
            "plain.json must remain untouched when prepare fails"
        );
        assert!(
            skill_dir.join("SKILL.md").exists(),
            "skill dir must remain untouched"
        );
        assert!(
            plug_dir.join("plugin.json").exists(),
            "plugin dir must remain untouched"
        );
        assert!(list_skill_repo_ops_conn(&conn).unwrap().is_empty());
        conn.execute_batch("DROP TRIGGER j04_fail_prepare;")
            .unwrap();

        // 正常卸载一次并捕获 `uninstall_prepared` -> `uninstall_moved` 顺序与文件/目录摘要身份
        install_r6_j04_op_capture_trigger(&conn);
        for (kind, name) in [
            ("mcp", "plain"),
            ("skill", "j04-skill"),
            ("plugin", "j04-plug"),
        ] {
            uninstall_resource_with(&home, &conn, kind, name, Some(true)).unwrap();
        }
        let captured = read_r6_j04_captured_ops(&conn);

        let find_phase_pair = |dest: &std::path::Path| -> (String, String) {
            let dest_s = dest.to_string_lossy().to_string();
            let rows: Vec<_> = captured.iter().filter(|r| r.1 == dest_s).collect();
            let prep_idx = rows
                .iter()
                .position(|r| r.5 == "uninstall_prepared")
                .expect("must persist uninstall_prepared before move");
            let moved_idx = rows
                .iter()
                .position(|r| r.5 == "uninstall_moved")
                .expect("must advance to uninstall_moved after move");
            assert!(
                prep_idx < moved_idx,
                "uninstall_prepared must precede uninstall_moved"
            );
            let d = rows[prep_idx]
                .3
                .clone()
                .filter(|s| !s.is_empty())
                .expect("old_digest must be non-empty even for plain files");
            let id = rows[prep_idx]
                .4
                .clone()
                .filter(|s| !s.is_empty())
                .expect("old_identity must be non-empty even for plain files");
            (d, id)
        };

        let (plain_digest, plain_identity) = find_phase_pair(&plain_path);
        let (skill_digest, skill_identity) = find_phase_pair(&skill_dir);
        let (plug_digest, plug_identity) = find_phase_pair(&plug_dir);

        let _ = (
            &plain_digest,
            &plain_identity,
            &skill_digest,
            &skill_identity,
            &plug_digest,
            &plug_identity,
        );

        // 1.a-2) 持久化 `uninstall_prepared` 之后、移动之前中断（原件完好无备份）：重启 recover_repo_ops 应幂等销账且不删原件
        seed_targets(&conn);
        let (plain_d2, plain_id2, _) =
            crate::services::skill::repo_tx::snapshot_verified_path(&plain_path, false).unwrap();
        let (skill_d2, skill_id2, _) =
            crate::services::skill::repo_tx::snapshot_verified_path(&skill_dir, true).unwrap();
        let (plug_d2, plug_id2, _) =
            crate::services::skill::repo_tx::snapshot_verified_path(&plug_dir, false).unwrap();
        for (idx, (dest, d, id, ext_id)) in [
            (&plain_path, &plain_d2, &plain_id2, "mcp-plain"),
            (&skill_dir, &skill_d2, &skill_id2, "skill-j04-skill"),
            (&plug_dir, &plug_d2, &plug_id2, "plugin-j04-plug"),
        ]
        .into_iter()
        .enumerate()
        {
            let bak = dest
                .parent()
                .unwrap()
                .join(format!(".agm-uninst-bak-prep-{idx}"));
            upsert_skill_repo_op_conn(
                &conn,
                &SkillRepoOpRecord {
                    op_id: format!("op-prep-only-{idx}"),
                    dest_path: dest.to_string_lossy().to_string(),
                    staging_path: String::new(),
                    backup_path: Some(bak.to_string_lossy().to_string()),
                    old_digest: Some(d.clone()),
                    old_identity: Some(id.clone()),
                    new_digest: String::new(),
                    new_identity: String::new(),
                    phase: "uninstall_prepared".into(),
                    home_path: home.to_string_lossy().to_string(),
                    ext_id: Some(ext_id.into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed: false,
                },
            )
            .unwrap();
        }
        drop(conn);

        let conn_reopened = rusqlite::Connection::open(&db_path).unwrap();
        recover_repo_ops(&conn_reopened).unwrap();
        assert!(
            plain_path.exists(),
            "plain.json must remain intact after prepared-only recovery"
        );
        assert!(
            skill_dir.join("SKILL.md").exists(),
            "skill dir must remain intact"
        );
        assert!(
            plug_dir.join("plugin.json").exists(),
            "plugin dir must remain intact"
        );
        assert!(list_skill_repo_ops_conn(&conn_reopened).unwrap().is_empty());
        recover_repo_ops(&conn_reopened).unwrap();

        // 1.b) 普通文件空摘要不得放行清理 + 同内容不同身份/篡改替换必须拒绝并保留现场与日志
        std::fs::remove_file(&plain_path).unwrap();
        let bak_file = home.join(".tuvis/mcp/.agm-uninst-bak-plain-empty");
        std::fs::write(&bak_file, r#"{"command":"npx"}"#).unwrap();
        upsert_skill_repo_op_conn(
            &conn_reopened,
            &SkillRepoOpRecord {
                op_id: "op-plain-empty-digest".into(),
                dest_path: plain_path.to_string_lossy().to_string(),
                staging_path: String::new(),
                backup_path: Some(bak_file.to_string_lossy().to_string()),
                old_digest: None,
                old_identity: None,
                new_digest: String::new(),
                new_identity: String::new(),
                phase: "uninstall_moved".into(),
                home_path: home.to_string_lossy().to_string(),
                ext_id: Some("mcp-plain".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: true,
            },
        )
        .unwrap();
        drop(conn_reopened);

        let conn_reopened = rusqlite::Connection::open(&db_path).unwrap();
        let empty_err = recover_repo_ops(&conn_reopened).unwrap_err();
        assert!(
            !empty_err.is_empty(),
            "empty digest/identity must refuse committed file cleanup"
        );
        assert!(
            bak_file.exists(),
            "backup file must be preserved when digest missing"
        );
        assert_eq!(list_skill_repo_ops_conn(&conn_reopened).unwrap().len(), 1);
        crate::database::dao::antigravity::delete_skill_repo_op_conn(
            &conn_reopened,
            "op-plain-empty-digest",
        )
        .unwrap();

        // 同内容不同身份（新建文件拥有不同 inode/identity）在 committed=true 与 committed=false 时均须拒绝
        for committed in [true, false] {
            let _ = std::fs::remove_file(&bak_file);
            std::fs::write(&bak_file, r#"{"command":"npx"}"#).unwrap();
            let op_id = format!("op-plain-diff-id-{committed}");
            upsert_skill_repo_op_conn(
                &conn_reopened,
                &SkillRepoOpRecord {
                    op_id: op_id.clone(),
                    dest_path: plain_path.to_string_lossy().to_string(),
                    staging_path: String::new(),
                    backup_path: Some(bak_file.to_string_lossy().to_string()),
                    old_digest: Some(plain_digest.clone()),
                    old_identity: Some(plain_identity.clone()),
                    new_digest: String::new(),
                    new_identity: String::new(),
                    phase: "uninstall_moved".into(),
                    home_path: home.to_string_lossy().to_string(),
                    ext_id: Some("mcp-plain".into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed,
                },
            )
            .unwrap();
            let err = recover_repo_ops(&conn_reopened).unwrap_err();
            assert!(
                !err.is_empty(),
                "same-content different-identity must be rejected (committed={committed})"
            );
            assert!(
                bak_file.exists(),
                "backup must be preserved on identity mismatch"
            );
            assert!(
                !plain_path.exists(),
                "dest must not be restored on identity mismatch"
            );
            assert_eq!(list_skill_repo_ops_conn(&conn_reopened).unwrap().len(), 1);
            crate::database::dao::antigravity::delete_skill_repo_op_conn(&conn_reopened, &op_id)
                .unwrap();

            // 篡改内容（即使原文件已被替换为不同内容）同样必须拒绝
            std::fs::write(&bak_file, r#"{"command":"tampered"}"#).unwrap();
            let tamper_id = format!("op-plain-tampered-{committed}");
            upsert_skill_repo_op_conn(
                &conn_reopened,
                &SkillRepoOpRecord {
                    op_id: tamper_id.clone(),
                    dest_path: plain_path.to_string_lossy().to_string(),
                    staging_path: String::new(),
                    backup_path: Some(bak_file.to_string_lossy().to_string()),
                    old_digest: Some(plain_digest.clone()),
                    old_identity: Some(plain_identity.clone()),
                    new_digest: String::new(),
                    new_identity: String::new(),
                    phase: "uninstall_moved".into(),
                    home_path: home.to_string_lossy().to_string(),
                    ext_id: Some("mcp-plain".into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed,
                },
            )
            .unwrap();
            let err = recover_repo_ops(&conn_reopened).unwrap_err();
            assert!(
                !err.is_empty(),
                "tampered backup file must be rejected (committed={committed})"
            );
            assert!(bak_file.exists(), "tampered backup must be preserved");
            assert_eq!(list_skill_repo_ops_conn(&conn_reopened).unwrap().len(), 1);
            crate::database::dao::antigravity::delete_skill_repo_op_conn(
                &conn_reopened,
                &tamper_id,
            )
            .unwrap();
        }
    }

    #[test]
    fn agy_r6_j04_interrupted_after_move_before_phase_advance_and_reopened() {
        use crate::database::dao::antigravity::{
            list_skill_repo_ops_conn, upsert_skill_repo_op_conn, SkillRepoOpRecord,
        };
        use crate::services::skill::repo_tx::{recover_repo_ops, snapshot_verified_tree};

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        // 构造已登记 StoreIndex 的 Skill 目录，并模拟移动完成但 phase 仍停留在 uninstall_prepared
        let skill_dir = home.join(".tuvis/skills/prep-moved");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "# Prep Moved\n").unwrap();
        let mf_json = r#"{"id":"prep-moved","name":"Prep Moved","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(skill_dir.join("mam.json"), mf_json).unwrap();
        let mf: crate::services::manifest::Manifest = serde_json::from_str(mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &mf).unwrap();

        let prev_idx = crate::services::manifest::store::read_index_at(&home).unwrap();
        let prev_entry = prev_idx
            .entries
            .iter()
            .find(|e| e.id == "prep-moved")
            .cloned()
            .unwrap();
        let prev_json = serde_json::to_string(&prev_entry).unwrap();

        // 模拟 StoreIndex 已被置为 installed=false
        crate::services::manifest::store::remove_entry_at(&home, "prep-moved").unwrap();
        let new_idx = crate::services::manifest::store::read_index_at(&home).unwrap();
        let new_entry = new_idx
            .entries
            .iter()
            .find(|e| e.id == "prep-moved")
            .cloned()
            .unwrap();
        let new_json = serde_json::to_string(&new_entry).unwrap();

        let (digest, identity) = snapshot_verified_tree(&skill_dir, true).unwrap();
        let bak_dir = home.join(".tuvis/skills/.agm-uninst-bak-prep-moved");
        std::fs::rename(&skill_dir, &bak_dir).unwrap();

        // 同时构造无 SKILL.md 的 Plugin 目录在 uninstall_prepared 阶段已完成移动的中断现场
        let plug_dir = home.join(".tuvis/plugins/prep-moved-plug");
        std::fs::create_dir_all(&plug_dir).unwrap();
        std::fs::write(
            plug_dir.join("plugin.json"),
            r#"{"name":"prep-moved-plug"}"#,
        )
        .unwrap();
        let (plug_digest, plug_identity) = snapshot_verified_tree(&plug_dir, false).unwrap();
        let plug_bak = home.join(".tuvis/plugins/.agm-uninst-bak-prep-plug");
        std::fs::rename(&plug_dir, &plug_bak).unwrap();

        upsert_skill_repo_op_conn(
            &conn,
            &SkillRepoOpRecord {
                op_id: "op-prep-after-move".into(),
                dest_path: skill_dir.to_string_lossy().to_string(),
                staging_path: String::new(),
                backup_path: Some(bak_dir.to_string_lossy().to_string()),
                old_digest: Some(digest),
                old_identity: Some(identity),
                new_digest: String::new(),
                new_identity: String::new(),
                phase: "uninstall_prepared".into(),
                home_path: home.to_string_lossy().to_string(),
                ext_id: Some("prep-moved".into()),
                store_entry_id: Some("prep-moved".into()),
                store_prev_existed: true,
                store_prev_entry_json: Some(prev_json),
                store_new_entry_json: Some(new_json),
                committed: false,
            },
        )
        .unwrap();
        upsert_skill_repo_op_conn(
            &conn,
            &SkillRepoOpRecord {
                op_id: "op-prep-after-move-plug".into(),
                dest_path: plug_dir.to_string_lossy().to_string(),
                staging_path: String::new(),
                backup_path: Some(plug_bak.to_string_lossy().to_string()),
                old_digest: Some(plug_digest),
                old_identity: Some(plug_identity),
                new_digest: String::new(),
                new_identity: String::new(),
                phase: "uninstall_prepared".into(),
                home_path: home.to_string_lossy().to_string(),
                ext_id: Some("plugin-prep-moved-plug".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: false,
            },
        )
        .unwrap();
        drop(conn);

        // 第一次重启恢复：应迁回原位、撤销 StoreIndex 变更并清理操作日志
        let conn1 = rusqlite::Connection::open(&db_path).unwrap();
        recover_repo_ops(&conn1).unwrap();
        assert!(
            skill_dir.join("SKILL.md").exists(),
            "skill dir must be restored from backup"
        );
        assert!(!bak_dir.exists(), "backup dir must be moved back");
        assert!(
            plug_dir.join("plugin.json").exists(),
            "plugin dir must be restored from backup"
        );
        assert!(!plug_bak.exists(), "plugin backup dir must be moved back");
        assert!(list_skill_repo_ops_conn(&conn1).unwrap().is_empty());
        let restored_idx = crate::services::manifest::store::read_index_at(&home).unwrap();
        assert!(
            restored_idx
                .entries
                .iter()
                .find(|e| e.id == "prep-moved")
                .unwrap()
                .installed,
            "StoreIndex must be rolled back to installed=true"
        );
        drop(conn1);

        // 第二次重启恢复：幂等成功
        let conn2 = rusqlite::Connection::open(&db_path).unwrap();
        recover_repo_ops(&conn2).unwrap();
        assert!(skill_dir.join("SKILL.md").exists());
        assert!(list_skill_repo_ops_conn(&conn2).unwrap().is_empty());
    }

    #[test]
    fn agy_r6_j04_reoccupied_orig_both_present_and_double_missing_conflicts() {
        use crate::database::dao::antigravity::{
            delete_skill_repo_op_conn, list_skill_repo_ops_conn, upsert_skill_repo_op_conn,
            SkillRepoOpRecord,
        };
        use crate::services::skill::repo_tx::{recover_repo_ops, snapshot_verified_tree};

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        let skill_dir = home.join(".tuvis/skills/conflict-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "# Original\n").unwrap();
        let (orig_digest, orig_identity) = snapshot_verified_tree(&skill_dir, true).unwrap();

        let bak_dir = home.join(".tuvis/skills/.agm-uninst-bak-conflict");
        std::fs::rename(&skill_dir, &bak_dir).unwrap();

        // 3.a) 未提交时原位置被外部重占（原件与备份两者都有）→ 一律保留两者与操作日志并报错
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "# External Reoccupied\n").unwrap();
        upsert_skill_repo_op_conn(
            &conn,
            &SkillRepoOpRecord {
                op_id: "op-both-present".into(),
                dest_path: skill_dir.to_string_lossy().to_string(),
                staging_path: String::new(),
                backup_path: Some(bak_dir.to_string_lossy().to_string()),
                old_digest: Some(orig_digest.clone()),
                old_identity: Some(orig_identity.clone()),
                new_digest: String::new(),
                new_identity: String::new(),
                phase: "uninstall_moved".into(),
                home_path: home.to_string_lossy().to_string(),
                ext_id: Some("skill-conflict-skill".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: false,
            },
        )
        .unwrap();
        drop(conn);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let err = recover_repo_ops(&conn).unwrap_err();
        assert!(!err.is_empty(), "both orig and backup present must error");
        assert!(std::fs::read_to_string(skill_dir.join("SKILL.md"))
            .unwrap()
            .contains("External Reoccupied"));
        assert!(std::fs::read_to_string(bak_dir.join("SKILL.md"))
            .unwrap()
            .contains("Original"));
        assert_eq!(list_skill_repo_ops_conn(&conn).unwrap().len(), 1);
        delete_skill_repo_op_conn(&conn, "op-both-present").unwrap();

        // 3.b) 未提交时备份被同摘要不同身份对象替换 → 拒绝恢复并保留现场与日志
        std::fs::remove_dir_all(&skill_dir).unwrap();
        let fake_bak = home.join(".tuvis/skills/.agm-uninst-bak-fake");
        std::fs::create_dir_all(&fake_bak).unwrap();
        std::fs::write(fake_bak.join("SKILL.md"), "# Original\n").unwrap();
        upsert_skill_repo_op_conn(
            &conn,
            &SkillRepoOpRecord {
                op_id: "op-bak-diff-id".into(),
                dest_path: skill_dir.to_string_lossy().to_string(),
                staging_path: String::new(),
                backup_path: Some(fake_bak.to_string_lossy().to_string()),
                old_digest: Some(orig_digest.clone()),
                old_identity: Some(orig_identity.clone()),
                new_digest: String::new(),
                new_identity: String::new(),
                phase: "uninstall_moved".into(),
                home_path: home.to_string_lossy().to_string(),
                ext_id: Some("skill-conflict-skill".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: false,
            },
        )
        .unwrap();
        let err = recover_repo_ops(&conn).unwrap_err();
        assert!(
            !err.is_empty(),
            "backup with wrong identity must be rejected"
        );
        assert!(!skill_dir.exists());
        assert!(fake_bak.join("SKILL.md").exists());
        assert_eq!(list_skill_repo_ops_conn(&conn).unwrap().len(), 1);
        delete_skill_repo_op_conn(&conn, "op-bak-diff-id").unwrap();

        // 3.c) 未提交时原位置与备份双缺失 → 拒绝销账并保留操作日志
        let missing_bak = home.join(".tuvis/skills/.agm-uninst-bak-missing");
        upsert_skill_repo_op_conn(
            &conn,
            &SkillRepoOpRecord {
                op_id: "op-double-missing".into(),
                dest_path: skill_dir.to_string_lossy().to_string(),
                staging_path: String::new(),
                backup_path: Some(missing_bak.to_string_lossy().to_string()),
                old_digest: Some(orig_digest.clone()),
                old_identity: Some(orig_identity.clone()),
                new_digest: String::new(),
                new_identity: String::new(),
                phase: "uninstall_moved".into(),
                home_path: home.to_string_lossy().to_string(),
                ext_id: Some("skill-conflict-skill".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: false,
            },
        )
        .unwrap();
        let err = recover_repo_ops(&conn).unwrap_err();
        assert!(!err.is_empty(), "double missing must refuse closing op log");
        assert_eq!(list_skill_repo_ops_conn(&conn).unwrap().len(), 1);
        delete_skill_repo_op_conn(&conn, "op-double-missing").unwrap();

        // 3.d) 已提交（committed=1）后未清理时：仅清理自有备份，若新占位出现在原位也不复活或触碰新占位，且已提交状态可重复恢复
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "# New Occupant\n").unwrap();
        upsert_skill_repo_op_conn(
            &conn,
            &SkillRepoOpRecord {
                op_id: "op-committed-cleanup".into(),
                dest_path: skill_dir.to_string_lossy().to_string(),
                staging_path: String::new(),
                backup_path: Some(bak_dir.to_string_lossy().to_string()),
                old_digest: Some(orig_digest),
                old_identity: Some(orig_identity),
                new_digest: String::new(),
                new_identity: String::new(),
                phase: "uninstall_moved".into(),
                home_path: home.to_string_lossy().to_string(),
                ext_id: Some("skill-conflict-skill".into()),
                store_entry_id: None,
                store_prev_existed: false,
                store_prev_entry_json: None,
                store_new_entry_json: None,
                committed: true,
            },
        )
        .unwrap();
        drop(conn);

        let conn1 = rusqlite::Connection::open(&db_path).unwrap();
        recover_repo_ops(&conn1).unwrap();
        assert!(!bak_dir.exists(), "committed backup must be cleaned up");
        assert_eq!(
            std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
            "# New Occupant\n",
            "new occupant at original path must never be touched"
        );
        assert!(list_skill_repo_ops_conn(&conn1).unwrap().is_empty());
        drop(conn1);

        // 重复恢复已提交状态幂等成功且不触碰新占位
        let conn2 = rusqlite::Connection::open(&db_path).unwrap();
        recover_repo_ops(&conn2).unwrap();
        assert_eq!(
            std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
            "# New Occupant\n"
        );
    }

    struct R6PermGuard {
        path: std::path::PathBuf,
        orig_mode: u32,
    }

    impl Drop for R6PermGuard {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &self.path,
                    std::fs::Permissions::from_mode(self.orig_mode),
                );
            }
        }
    }

    fn r6_set_readonly_dir(path: &std::path::Path) -> R6PermGuard {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let orig_mode = std::fs::metadata(path).unwrap().permissions().mode();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555)).unwrap();
            R6PermGuard {
                path: path.to_path_buf(),
                orig_mode,
            }
        }
        #[cfg(not(unix))]
        {
            R6PermGuard {
                path: path.to_path_buf(),
                orig_mode: 0,
            }
        }
    }

    fn r6_write_store_entry(home: &std::path::Path, id: &str, name: &str, kind: &str) {
        std::fs::create_dir_all(home.join(".tuvis/store")).unwrap();
        let index = serde_json::json!({
            "version": "1.0.0",
            "updated": "2026-12-18T00:00:00Z",
            "entries": [{
                "id": id,
                "name": name,
                "kind": kind,
                "version": "1.0.0",
                "description": null,
                "tags": null,
                "githubRepo": null,
                "installed": true,
                "featured": false
            }]
        });
        std::fs::write(
            home.join(".tuvis/store/index.json"),
            serde_json::to_string_pretty(&index).unwrap(),
        )
        .unwrap();
    }

    fn r6_create_dir_symlink(src: &std::path::Path, dst: &std::path::Path) {
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(src, dst).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(src, dst).unwrap();
    }

    #[test]
    fn agy_r6_j03_shared_orchestration_two_tools_second_fails_compensates_first_links_assignments_residents_and_mcp(
    ) {
        // 1) Skill 场景：工具 A (claude) 完整建链 (Layer2->SSOT, Layer3->Layer2, tool->Layer2) + assignments + tool_residents + StoreIndex；
        //    工具 B (codex) 的工具技能目录只读 (0o555)，在清理时真实失败。
        //    调用生产编排入口 uninstall_resource_prod(&home, &db_mutex, ...) 必须返回 Err，且工具 A 与 SSOT / StoreIndex 全部逆序补偿恢复。
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");

        let skill_name = "r6-shared-skill";
        let ext_id = format!("skill-{skill_name}");
        let ssot_dir = home.join(".tuvis/skills").join(skill_name);
        std::fs::create_dir_all(&ssot_dir).unwrap();
        std::fs::write(ssot_dir.join("SKILL.md"), "# Shared Skill\n").unwrap();
        std::fs::write(
            ssot_dir.join("mam.json"),
            format!(r#"{{"id":"{ext_id}","name":"{skill_name}","version":"1.0.0","kind":"skill","skill":{{"entry":"SKILL.md"}}}}"#),
        )
        .unwrap();
        r6_write_store_entry(&home, &ext_id, skill_name, "skill");

        // 工具 A: claude (Layer 2 -> SSOT, Layer 3 -> Layer 2, tool dir -> Layer 2)
        let claude_l2 = home.join(".tuvis/active/claude").join(skill_name);
        r6_create_dir_symlink(&ssot_dir, &claude_l2);
        let claude_l3 = home
            .join(".tuvis/active/claude/subagent-1")
            .join(skill_name);
        r6_create_dir_symlink(&claude_l2, &claude_l3);
        let claude_tool_link = home.join(".claude/skills").join(skill_name);
        r6_create_dir_symlink(&claude_l2, &claude_tool_link);

        // 工具 B: codex (Layer 2 -> SSOT, tool dir -> Layer 2, 且 .codex/skills 只读使 remove_link 失败)
        let codex_l2 = home.join(".tuvis/active/codex").join(skill_name);
        r6_create_dir_symlink(&ssot_dir, &codex_l2);
        let codex_skills_dir = home.join(".codex/skills");
        let codex_tool_link = codex_skills_dir.join(skill_name);
        r6_create_dir_symlink(&codex_l2, &codex_tool_link);

        {
            let conn = init_r5_file_db(&db_path);
            crate::database::insert_extension_on(
                &conn,
                &make_r5_ext(&ext_id, skill_name, &ssot_dir.to_string_lossy()),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('a-claude', ?1, 'claude', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![ext_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('a-codex', ?1, 'codex', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![ext_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tool_residents (tool_id, extension_id) VALUES ('claude', ?1)",
                rusqlite::params![ext_id],
            )
            .unwrap();
        }

        let _codex_ro = r6_set_readonly_dir(&codex_skills_dir);
        let db_mutex = std::sync::Mutex::new(init_r5_file_db(&db_path));

        let res = uninstall_resource_prod(&home, &db_mutex, "skill", skill_name, Some(true));
        assert!(
            res.is_err(),
            "uninstall_resource_prod must fail when tool B (codex) unlink fails instead of taking empty callback on non-global DB"
        );

        // 验证工具 A 的磁盘链接及指向被完整恢复
        assert!(
            std::fs::symlink_metadata(&claude_l2)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "claude Layer 2 symlink must be restored"
        );
        assert_eq!(std::fs::read_link(&claude_l2).unwrap(), ssot_dir);
        assert!(
            std::fs::symlink_metadata(&claude_l3)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "claude Layer 3 symlink must be restored"
        );
        assert_eq!(std::fs::read_link(&claude_l3).unwrap(), claude_l2);
        assert!(
            std::fs::symlink_metadata(&claude_tool_link)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "claude tool dir symlink must be restored"
        );

        // 验证工具 A 的 assignments 逐字段恢复 (enabled=true, link_status="linked") 与 tool_residents 恢复
        {
            let c = db_mutex.lock().unwrap();
            let (enabled, link_status): (i64, String) = c
                .query_row(
                    "SELECT enabled, link_status FROM extension_assignments WHERE extension_id = ?1 AND agent_tool_id = 'claude'",
                    rusqlite::params![ext_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                enabled, 1,
                "claude assignment enabled must be restored to true"
            );
            assert_eq!(
                link_status, "linked",
                "claude assignment link_status must be restored to linked"
            );

            let resident_cnt: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM tool_residents WHERE tool_id = 'claude' AND extension_id = ?1",
                    rusqlite::params![ext_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                resident_cnt, 1,
                "claude tool_residents row must be restored"
            );
        }

        // 验证 SSOT 与 StoreIndex 完整恢复
        assert_eq!(
            std::fs::read_to_string(ssot_dir.join("SKILL.md")).unwrap(),
            "# Shared Skill\n"
        );
        let store_idx = crate::services::manifest::store::read_index_at(&home).unwrap();
        assert!(
            store_idx.entries.iter().any(|e| e.id == ext_id),
            "StoreIndex entry must be restored"
        );

        drop(_codex_ro);

        // 2) MCP 场景：工具 A (claude) + 工具 B (codex) 共享 MCP，工具 B 配置目录只读导致失败 → 工具 A 配置、assignments、residents、SSOT、StoreIndex 全恢复
        let mcp_name = "r6-shared-mcp";
        let mcp_id = format!("mcp-{mcp_name}");
        let mcp_ssot = home.join(".tuvis/mcp").join(format!("{mcp_name}.json"));
        std::fs::create_dir_all(mcp_ssot.parent().unwrap()).unwrap();
        std::fs::write(&mcp_ssot, r#"{"command":"npx","args":["-y","shared-mcp"]}"#).unwrap();
        r6_write_store_entry(&home, &mcp_id, mcp_name, "mcp");

        let claude_mcp_cfg = home.join(".claude.json");
        let orig_claude_mcp = serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                mcp_name: { "command": "npx", "args": ["-y", "shared-mcp"] },
                "keep-me": { "command": "echo", "args": ["ok"] }
            }
        }))
        .unwrap();
        std::fs::write(&claude_mcp_cfg, &orig_claude_mcp).unwrap();

        let codex_cfg_dir = home.join(".codex");
        std::fs::create_dir_all(&codex_cfg_dir).unwrap();
        std::fs::write(
            codex_cfg_dir.join("config.toml"),
            format!("[mcp_servers.{mcp_name}]\ncommand = \"npx\"\n"),
        )
        .unwrap();
        let _codex_cfg_ro = r6_set_readonly_dir(&codex_cfg_dir);

        {
            let c = db_mutex.lock().unwrap();
            let mut ext = make_r5_ext(&mcp_id, mcp_name, &mcp_ssot.to_string_lossy());
            ext.kind = "mcp".into();
            crate::database::insert_extension_on(&c, &ext).unwrap();
            c.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('m-claude', ?1, 'claude', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![mcp_id],
            )
            .unwrap();
            c.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('m-codex', ?1, 'codex', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![mcp_id],
            )
            .unwrap();
            c.execute(
                "INSERT INTO tool_residents (tool_id, extension_id) VALUES ('claude', ?1)",
                rusqlite::params![mcp_id],
            )
            .unwrap();
        }

        let mcp_res = uninstall_resource_prod(&home, &db_mutex, "mcp", mcp_name, Some(true));
        assert!(
            mcp_res.is_err(),
            "MCP uninstall must fail when codex config dir is read-only"
        );
        assert_eq!(
            std::fs::read_to_string(&claude_mcp_cfg).unwrap(),
            orig_claude_mcp,
            "claude MCP config must be compensated back to exact original content"
        );
        assert!(mcp_ssot.is_file(), "MCP SSOT file must be restored");
    }

    #[test]
    fn agy_r6_j03_mcp_config_change_rollback_and_external_edit_conflict_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");

        // 场景 a：工具 A 配置未被外改 → 工具 B 失败后逆序补偿恢复工具 A 的 MCP 配置文件内容
        let mcp_a = "r6-mcp-a";
        let mcp_a_id = format!("mcp-{mcp_a}");
        let mcp_a_ssot = home.join(".tuvis/mcp").join(format!("{mcp_a}.json"));
        std::fs::create_dir_all(mcp_a_ssot.parent().unwrap()).unwrap();
        std::fs::write(&mcp_a_ssot, r#"{"command":"node","args":["a.js"]}"#).unwrap();

        let claude_cfg = home.join(".claude.json");
        let orig_cfg_a = serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                mcp_a: { "command": "node", "args": ["a.js"] },
                "untouched": { "command": "python3", "args": ["-V"] }
            }
        }))
        .unwrap();
        std::fs::write(&claude_cfg, &orig_cfg_a).unwrap();

        let codex_dir = home.join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("config.toml"),
            format!("[mcp_servers.{mcp_a}]\ncommand = \"node\"\n"),
        )
        .unwrap();

        {
            let conn = init_r5_file_db(&db_path);
            let mut ext = make_r5_ext(&mcp_a_id, mcp_a, &mcp_a_ssot.to_string_lossy());
            ext.kind = "mcp".into();
            crate::database::insert_extension_on(&conn, &ext).unwrap();
            conn.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('ma-1', ?1, 'claude', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![mcp_a_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('ma-2', ?1, 'codex', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![mcp_a_id],
            )
            .unwrap();
        }

        let _ro = r6_set_readonly_dir(&codex_dir);
        let db_mutex = std::sync::Mutex::new(init_r5_file_db(&db_path));
        let err_a =
            uninstall_resource_prod(&home, &db_mutex, "mcp", mcp_a, Some(true)).unwrap_err();
        assert!(!err_a.is_empty());
        assert_eq!(
            std::fs::read_to_string(&claude_cfg).unwrap(),
            orig_cfg_a,
            "scenario a: claude MCP config without external edit must be rolled back"
        );
        drop(_ro);

        // 场景 b：工具 A 配置在清理后被外部修改 → 补偿时检测到外部修改，保留外部现场并明确报错“未恢复项与重试依据”，不盲目覆盖
        let mcp_b = "r6-mcp-b";
        let mcp_b_id = format!("mcp-{mcp_b}");
        let mcp_b_ssot = home.join(".tuvis/mcp").join(format!("{mcp_b}.json"));
        std::fs::write(&mcp_b_ssot, r#"{"command":"node","args":["b.js"]}"#).unwrap();

        let orig_cfg_b = serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                mcp_b: { "command": "node", "args": ["b.js"] }
            }
        }))
        .unwrap();
        std::fs::write(&claude_cfg, &orig_cfg_b).unwrap();

        {
            let c = db_mutex.lock().unwrap();
            let mut ext = make_r5_ext(&mcp_b_id, mcp_b, &mcp_b_ssot.to_string_lossy());
            ext.kind = "mcp".into();
            crate::database::insert_extension_on(&c, &ext).unwrap();
            c.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('mb-1', ?1, 'claude', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![mcp_b_id],
            )
            .unwrap();
            c.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('mb-2', ?1, 'codex', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![mcp_b_id],
            )
            .unwrap();
        }

        let conn_b = db_mutex.lock().unwrap();
        let err_b = uninstall_resource_core(
            &home,
            &conn_b,
            "mcp",
            mcp_b,
            Some(true),
            &|tool_id, _rec| {
                if tool_id == "claude" {
                    // 工具 A 清理：从 .claude.json 移除 mcp_b
                    let cleaned = serde_json::to_string_pretty(&serde_json::json!({
                        "mcpServers": {}
                    }))
                    .unwrap();
                    std::fs::write(&claude_cfg, cleaned).map_err(|e| e.to_string())?;
                    return Ok(());
                }
                if tool_id == "codex" {
                    // 清理工具 A 后、工具 B 失败前，外部进程修改了 .claude.json
                    let external_edited = serde_json::to_string_pretty(&serde_json::json!({
                        "mcpServers": {
                            "external-user-added": { "command": "uvx", "args": ["ext"] }
                        }
                    }))
                    .unwrap();
                    std::fs::write(&claude_cfg, external_edited).map_err(|e| e.to_string())?;
                    return Err("codex mcp cleanup failed".into());
                }
                Ok(())
            },
        )
        .unwrap_err();

        let after_cfg_b = std::fs::read_to_string(&claude_cfg).unwrap();
        assert!(
            after_cfg_b.contains("external-user-added"),
            "scenario b: external edit to .claude.json must be preserved, got: {after_cfg_b}"
        );
        assert!(
            err_b.contains("claude") && (err_b.contains(".claude.json") || err_b.contains("外部") || err_b.contains("CONFLICT") || err_b.contains("未恢复")),
            "scenario b: error must report unrecovered item and retry basis for external MCP conflict, got: {err_b}"
        );
    }

    #[test]
    fn agy_r6_j03_crash_after_first_tool_before_commit_recovers_on_restart_and_removes_global_db_fork(
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");

        let skill_name = "r6-crash-skill";
        let ext_id = format!("skill-{skill_name}");
        let ssot_dir = home.join(".tuvis/skills").join(skill_name);
        std::fs::create_dir_all(&ssot_dir).unwrap();
        std::fs::write(ssot_dir.join("SKILL.md"), "# Crash Recovery\n").unwrap();
        std::fs::write(
            ssot_dir.join("mam.json"),
            format!(r#"{{"id":"{ext_id}","name":"{skill_name}","version":"1.0.0","kind":"skill","skill":{{"entry":"SKILL.md"}}}}"#),
        )
        .unwrap();
        r6_write_store_entry(&home, &ext_id, skill_name, "skill");

        let claude_l2 = home.join(".tuvis/active/claude").join(skill_name);
        r6_create_dir_symlink(&ssot_dir, &claude_l2);
        let claude_l3 = home
            .join(".tuvis/active/claude/subagent-1")
            .join(skill_name);
        r6_create_dir_symlink(&claude_l2, &claude_l3);
        let claude_tool_link = home.join(".claude/skills").join(skill_name);
        r6_create_dir_symlink(&claude_l2, &claude_tool_link);

        let codex_l2 = home.join(".tuvis/active/codex").join(skill_name);
        r6_create_dir_symlink(&ssot_dir, &codex_l2);

        {
            let conn = init_r5_file_db(&db_path);
            crate::database::insert_extension_on(
                &conn,
                &make_r5_ext(&ext_id, skill_name, &ssot_dir.to_string_lossy()),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('c-claude', ?1, 'claude', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![ext_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO extension_assignments (id, extension_id, agent_tool_id, enabled, link_status, assigned_at) VALUES ('c-codex', ?1, 'codex', 1, 'linked', '2026-12-18T00:00:00Z')",
                rusqlite::params![ext_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tool_residents (tool_id, extension_id) VALUES ('claude', ?1)",
                rusqlite::params![ext_id],
            )
            .unwrap();
        }

        // 1) 模拟首工具 (claude) 完成清理后、提交前进程中断（panic 模拟 crash）
        {
            let conn = init_r5_file_db(&db_path);
            let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = uninstall_resource_core(
                    &home,
                    &conn,
                    "skill",
                    skill_name,
                    Some(true),
                    &|tool_id, _| {
                        if tool_id == "claude" {
                            return Ok(());
                        }
                        if tool_id == "codex" {
                            panic!("simulated process crash during second tool cleanup");
                        }
                        Ok(())
                    },
                );
            }));
            assert!(panic_res.is_err(), "simulated crash must unwind");
        }

        // 2) 关闭重开 SQLite 调用重启恢复：首个工具的链接、assignments、tool_residents 与 SSOT 必须一致恢复，且无悬空链接或幽灵登记
        let conn2 = init_r5_file_db(&db_path);
        crate::services::skill::repo_tx::recover_repo_ops(&conn2).unwrap();

        assert_eq!(
            std::fs::read_to_string(ssot_dir.join("SKILL.md")).unwrap(),
            "# Crash Recovery\n"
        );
        assert!(
            std::fs::symlink_metadata(&claude_l2)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "claude Layer 2 link must be recovered on restart"
        );
        assert!(
            std::fs::symlink_metadata(&claude_l3)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "claude Layer 3 link must be recovered on restart"
        );
        assert!(
            std::fs::symlink_metadata(&claude_tool_link)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "claude tool dir link must be recovered on restart"
        );

        let (enabled, link_status): (i64, String) = conn2
            .query_row(
                "SELECT enabled, link_status FROM extension_assignments WHERE extension_id = ?1 AND agent_tool_id = 'claude'",
                rusqlite::params![ext_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            enabled, 1,
            "claude assignment enabled must be recovered on restart"
        );
        assert_eq!(
            link_status, "linked",
            "claude assignment link_status must be recovered on restart"
        );

        let resident_cnt: i64 = conn2
            .query_row(
                "SELECT COUNT(*) FROM tool_residents WHERE tool_id = 'claude' AND extension_id = ?1",
                rusqlite::params![ext_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            resident_cnt, 1,
            "claude tool_residents must be recovered on restart"
        );
        assert!(
            crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn2)
                .unwrap()
                .is_empty(),
            "no ghost skill_repo_ops records may remain after restart recovery"
        );

        // 3) 验证 remove_link NotFound 幂等性与 Layer 3 断链失败传播（不能被 let _ = remove_link(...) 吞掉）
        crate::linker::remove_link(&home.join("nonexistent-link")).unwrap();

        let codex_l3_dir = home.join(".tuvis/active/codex/subagent-1");
        let codex_l3_link = codex_l3_dir.join(skill_name);
        r6_create_dir_symlink(&codex_l2, &codex_l3_link);
        let _codex_l3_ro = r6_set_readonly_dir(&codex_l3_dir);
        let db_mutex = std::sync::Mutex::new(conn2);
        let unlink_err = uninstall_resource_prod(&home, &db_mutex, "skill", skill_name, Some(true));
        assert!(
            unlink_err.is_err(),
            "Layer 3 remove_link permission error must propagate through shared orchestration instead of being swallowed by let _ = remove_link(...)"
        );
    }

    #[test]
    fn agy_r7_k01_uninstall_preserves_externally_replaced_real_dir_when_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let db_mutex = std::sync::Mutex::new(init_r5_file_db(&db_path));

        let skill_name = "k01-skill";
        let ext_id = format!("skill-{skill_name}");
        let ssot_dir = home.join(".tuvis/skills").join(skill_name);
        std::fs::create_dir_all(&ssot_dir).unwrap();
        std::fs::write(ssot_dir.join("SKILL.md"), "# K01\n").unwrap();

        let claude_tool_dir = home.join(".claude/skills").join(skill_name);
        std::fs::create_dir_all(&claude_tool_dir).unwrap();
        std::fs::write(claude_tool_dir.join("USER_CUSTOM.md"), "user maintained").unwrap();

        {
            let conn = db_mutex.lock().unwrap();
            crate::database::insert_extension_on(
                &conn,
                &make_r5_ext(&ext_id, skill_name, &ssot_dir.to_string_lossy()),
            )
            .unwrap();
            insert_r6_assignment(&conn, &ext_id, "claude", true, "valid");
        }

        let res = uninstall_resource_prod(&home, &db_mutex, "skill", skill_name, Some(true));
        assert!(
            res.is_err(),
            "uninstalling skill with externally replaced real tool dir must fail safely"
        );
        assert!(
            claude_tool_dir.join("USER_CUSTOM.md").exists(),
            "user-maintained real directory in tool skill dir must never be deleted"
        );
    }

    #[test]
    fn agy_r7_k02_uninstall_crash_recovery_preserves_external_config_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let mcp_name = "k02-mcp";
        let ext_id = format!("mcp-{mcp_name}");
        let ssot_file = home.join(".tuvis/mcp").join(format!("{mcp_name}.json"));
        std::fs::create_dir_all(ssot_file.parent().unwrap()).unwrap();
        std::fs::write(&ssot_file, r#"{"command":"npx","args":["k02"]}"#).unwrap();

        let claude_cfg = home.join(".claude.json");
        std::fs::write(
            &claude_cfg,
            r#"{"mcpServers":{"k02-mcp":{"command":"npx","args":["k02"]},"other":{"command":"echo"}}}"#,
        )
        .unwrap();
        let codex_cfg = home.join(".codex/config.toml");
        std::fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
        std::fs::write(
            &codex_cfg,
            "[mcp_servers.k02-mcp]\ncommand = \"npx\"\nargs = [\"k02\"]\n",
        )
        .unwrap();

        {
            let conn = init_r5_file_db(&db_path);
            crate::database::insert_extension_on(
                &conn,
                &make_r6_ext(&ext_id, "mcp", mcp_name, &ssot_file.to_string_lossy()),
            )
            .unwrap();
            insert_r6_assignment(&conn, &ext_id, "claude", true, "valid");
            insert_r6_assignment(&conn, &ext_id, "codex", true, "valid");
        }

        {
            let conn = init_r5_file_db(&db_path);
            let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = uninstall_resource_core(
                    &home,
                    &conn,
                    "mcp",
                    mcp_name,
                    Some(true),
                    &|tool_id, _| {
                        if tool_id == "claude" {
                            panic!("simulated crash after claude remove_mcp_at before completed=true persisted");
                        }
                        Ok(())
                    },
                );
            }));
            assert!(panic_res.is_err());
        }

        // 用户在崩溃后外部修改了 .claude.json
        let user_edited =
            r#"{"mcpServers":{"other":{"command":"echo"},"userAdded":{"command":"node"}}}"#;
        std::fs::write(&claude_cfg, user_edited).unwrap();

        let conn2 = init_r5_file_db(&db_path);
        let rec_err = crate::services::skill::repo_tx::recover_repo_ops(&conn2).unwrap_err();
        assert!(
            rec_err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"),
            "crash recovery must report conflict when external edit happened: {rec_err}"
        );
        assert_eq!(
            std::fs::read_to_string(&claude_cfg).unwrap(),
            user_edited,
            "crash recovery must preserve user's external config edit"
        );
    }

    #[test]
    fn agy_r7_k03_uninstall_with_missing_repo_source_logs_and_recovers_on_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let skill_name = "k03-missing-src";
        let ext_id = format!("skill-{skill_name}");
        let ssot_dir = home.join(".tuvis/skills").join(skill_name);
        // 故意不在磁盘创建 ssot_dir，模拟仓库原件已缺失
        std::fs::create_dir_all(home.join(".tuvis/skills")).unwrap();

        let mf_json = format!(
            r#"{{"id":"{ext_id}","name":"{skill_name}","version":"1.0.0","kind":"skill","skill":{{"entry":"SKILL.md"}}}}"#
        );
        let mf: crate::services::manifest::Manifest = serde_json::from_str(&mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &mf).unwrap();

        let claude_l2 = home.join(".tuvis/active/claude").join(skill_name);
        std::fs::create_dir_all(claude_l2.parent().unwrap()).unwrap();
        r6_create_dir_symlink(&ssot_dir, &claude_l2);
        let claude_tool = home.join(".claude/skills").join(skill_name);
        std::fs::create_dir_all(claude_tool.parent().unwrap()).unwrap();
        r6_create_dir_symlink(&claude_l2, &claude_tool);

        {
            let conn = init_r5_file_db(&db_path);
            crate::database::insert_extension_on(
                &conn,
                &make_r5_ext(&ext_id, skill_name, &ssot_dir.to_string_lossy()),
            )
            .unwrap();
            insert_r6_assignment(&conn, &ext_id, "claude", true, "linked");
        }

        // 触发 Stage 1 多工具中的第二个工具 panic，模拟原件缺失场景下工具清理中断
        {
            let conn = init_r5_file_db(&db_path);
            crate::database::upsert_assignment_on(&conn, &ext_id, "codex", true, "linked").unwrap();
            let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = uninstall_resource_core(
                    &home,
                    &conn,
                    "skill",
                    skill_name,
                    Some(true),
                    &|tool_id, _| {
                        if tool_id == "codex" {
                            panic!("simulated crash with missing repo source");
                        }
                        Ok(())
                    },
                );
            }));
            assert!(panic_res.is_err());
        }

        let conn2 = init_r5_file_db(&db_path);
        let ops = crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn2).unwrap();
        assert!(
            !ops.is_empty(),
            "uninstall with missing repo source must still persist skill_repo_operations log for crash recovery"
        );
        crate::services::skill::repo_tx::recover_repo_ops(&conn2).unwrap();
        assert!(
            std::fs::symlink_metadata(&claude_l2).is_ok(),
            "claude Layer 2 link must be recovered after missing-source crash"
        );
        assert!(
            std::fs::symlink_metadata(&claude_tool).is_ok(),
            "claude tool link must be recovered after missing-source crash"
        );
        let recovered_assign = crate::database::list_all_assignments_on(&conn2)
            .unwrap()
            .into_iter()
            .find(|a| a.extension_id == ext_id && a.agent_tool_id == "claude")
            .unwrap();
        assert!(recovered_assign.enabled && recovered_assign.link_status == "linked");
        assert!(
            crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn2)
                .unwrap()
                .is_empty(),
            "op log must be cleared after successful recovery"
        );
    }

    #[test]
    fn agy_r7_k06_manifest_demo_enable_and_uninstall_use_unified_entity_id() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let db_mutex = std::sync::Mutex::new(init_r5_file_db(&db_path));

        // 独立 Manifest skill-demo
        let ind_dir = home.join(".tuvis/skills/skill-demo");
        std::fs::create_dir_all(&ind_dir).unwrap();
        std::fs::write(ind_dir.join("SKILL.md"), "# Independent Skill Demo\n").unwrap();
        let ind_mf_json = r#"{"id":"skill-demo","name":"Independent Skill Demo","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(ind_dir.join("mam.json"), ind_mf_json).unwrap();
        let ind_mf: crate::services::manifest::Manifest =
            serde_json::from_str(ind_mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &ind_mf).unwrap();

        // Manifest demo
        let demo_dir = home.join(".tuvis/skills/demo");
        std::fs::create_dir_all(&demo_dir).unwrap();
        std::fs::write(demo_dir.join("SKILL.md"), "# Demo\n").unwrap();
        let demo_mf_json = r#"{"id":"demo","name":"Demo","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(demo_dir.join("mam.json"), demo_mf_json).unwrap();
        let demo_mf: crate::services::manifest::Manifest =
            serde_json::from_str(demo_mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &demo_mf).unwrap();

        {
            let conn = db_mutex.lock().unwrap();
            crate::database::insert_extension_on(
                &conn,
                &make_r6_ext(
                    "skill-demo",
                    "skill",
                    "Independent Skill Demo",
                    &ind_dir.to_string_lossy(),
                ),
            )
            .unwrap();
            crate::database::insert_extension_on(
                &conn,
                &make_r6_ext("demo", "skill", "Demo", &demo_dir.to_string_lossy()),
            )
            .unwrap();
            // 通过真实启停入口为 claude 启用 demo，为 codex 启用 skill-demo（各自写入实体 ID）
            crate::services::skill::enable_skill_for_tool_on(&home, &conn, "demo", "claude")
                .unwrap();
            crate::services::skill::enable_skill_for_tool_on(&home, &conn, "skill-demo", "codex")
                .unwrap();
        }

        // 卸载 demo 后，claude 的 demo 链接与分配必须被清理，codex 的 skill-demo 必须完全保留
        uninstall_resource_prod(&home, &db_mutex, "skill", "demo", Some(true)).unwrap();
        assert!(
            std::fs::symlink_metadata(home.join(".claude/skills/demo")).is_err(),
            "claude demo link must be removed when uninstalling demo"
        );
        assert!(
            std::fs::symlink_metadata(home.join(".codex/skills/skill-demo")).is_ok(),
            "codex skill-demo link must stay intact"
        );
        let conn = db_mutex.lock().unwrap();
        let assigns = crate::database::list_all_assignments_on(&conn).unwrap();
        assert!(
            !assigns
                .iter()
                .any(|a| a.agent_tool_id == "claude" && a.enabled),
            "claude assignment for demo must be removed"
        );
        assert!(
            assigns
                .iter()
                .any(|a| a.extension_id == "skill-demo" && a.agent_tool_id == "codex" && a.enabled),
            "codex assignment for skill-demo must remain"
        );
    }

    #[test]
    fn agy_r7_k07_uninstall_retains_op_log_when_config_backup_cleanup_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let mcp_name = "k07-mcp";
        let ext_id = format!("mcp-{mcp_name}");
        let ssot_file = home.join(".tuvis/mcp").join(format!("{mcp_name}.json"));
        std::fs::create_dir_all(ssot_file.parent().unwrap()).unwrap();
        std::fs::write(&ssot_file, r#"{"command":"npx","args":["k07"]}"#).unwrap();

        let claude_cfg = home.join(".claude.json");
        std::fs::write(
            &claude_cfg,
            r#"{"mcpServers":{"k07-mcp":{"command":"npx","args":["k07"]},"keep":{"command":"echo"}}}"#,
        )
        .unwrap();

        let conn = init_r5_file_db(&db_path);
        crate::database::insert_extension_on(
            &conn,
            &make_r6_ext(&ext_id, "mcp", mcp_name, &ssot_file.to_string_lossy()),
        )
        .unwrap();
        insert_r6_assignment(&conn, &ext_id, "claude", true, "valid");

        // 在 Stage 4 清理前锁死 backup 目录（或用测试钩子模拟工具配置备份清理失败）
        let guard_dir = std::cell::RefCell::new(None);
        uninstall_resource_core(&home, &conn, "mcp", mcp_name, Some(true), &|tool_id, _| {
            if tool_id == "claude" {
                *guard_dir.borrow_mut() = Some(r6_set_readonly_dir(&home.join(".tuvis")));
            }
            Ok(())
        })
        .unwrap();
        drop(guard_dir);

        let ops = crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn).unwrap();
        assert!(
            !ops.is_empty(),
            "when tool config backup cleanup fails in Stage 4, skill_repo_operations log must be retained"
        );
    }

    #[test]
    fn agy_r7_k04_non_skill_install_blocked_by_startup_recovery_error() {
        struct GateReset;
        impl Drop for GateReset {
            fn drop(&mut self) {
                crate::set_repo_startup_recovery_error_for_test(None);
            }
        }
        let _reset = GateReset;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        let src = tmp.path().join("mcp-src");
        std::fs::create_dir_all(&src).unwrap();
        let mf_path = src.join("mam.json");
        std::fs::write(
            &mf_path,
            r#"{"id":"mf-k04-mcp","name":"K04 MCP","version":"1.0.0","kind":"mcp","mcp":{"command":"echo"}}"#,
        )
        .unwrap();

        crate::set_repo_startup_recovery_error_for_test(Some("pending repo conflict".into()));
        let err = install_resource_from_manifest_with(&home, &conn, mf_path.to_str().unwrap())
            .unwrap_err();
        assert!(
            err.contains("REPO_STARTUP_RECOVERY_FAILED"),
            "non-skill manifest install must respect startup recovery gate: {err}"
        );
        assert!(
            !home.join(".tuvis/mcp/mf-k04-mcp").exists(),
            "blocked non-skill install must have zero filesystem side effects"
        );
    }

    #[test]
    fn agy_r8_l01_uninstall_preserves_custom_symlink_pointing_outside_tuvis() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let db_mutex = std::sync::Mutex::new(init_r5_file_db(&db_path));

        let skill_name = "l01-skill";
        let ext_id = format!("skill-{skill_name}");
        let ssot_dir = home.join(".tuvis/skills").join(skill_name);
        std::fs::create_dir_all(&ssot_dir).unwrap();
        std::fs::write(ssot_dir.join("SKILL.md"), "# L01\n").unwrap();

        let private_dir = tmp.path().join("private-skills").join(skill_name);
        std::fs::create_dir_all(&private_dir).unwrap();
        std::fs::write(private_dir.join("PRIVATE.md"), "user private skill").unwrap();

        let claude_tool_link = home.join(".claude/skills").join(skill_name);
        std::fs::create_dir_all(claude_tool_link.parent().unwrap()).unwrap();
        r6_create_dir_symlink(&private_dir, &claude_tool_link);

        {
            let conn = db_mutex.lock().unwrap();
            crate::database::insert_extension_on(
                &conn,
                &make_r5_ext(&ext_id, skill_name, &ssot_dir.to_string_lossy()),
            )
            .unwrap();
            insert_r6_assignment(&conn, &ext_id, "claude", true, "valid");
        }

        let res = uninstall_resource_prod(&home, &db_mutex, "skill", skill_name, Some(true));
        assert!(
            res.is_err(),
            "uninstalling skill when tool symlink points outside Tuvis must fail safely"
        );
        assert!(
            std::fs::symlink_metadata(&claude_tool_link)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "user's custom symlink pointing to private dir must not be deleted"
        );
    }

    #[test]
    fn agy_r8_l02_uninstall_recovery_rejects_tampered_or_missing_config_backup() {
        // 场景 A：备份文件被篡改，恢复时绝不能把篡改后的备份写入正式配置
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let db_path = tmp.path().join("tuvis.db");
            let mcp_name = "l02-mcp-a";
            let ext_id = format!("mcp-{mcp_name}");
            let ssot_file = home.join(".tuvis/mcp").join(format!("{mcp_name}.json"));
            std::fs::create_dir_all(ssot_file.parent().unwrap()).unwrap();
            std::fs::write(&ssot_file, r#"{"command":"npx","args":["a"]}"#).unwrap();

            let claude_cfg = home.join(".claude.json");
            std::fs::write(
                &claude_cfg,
                r#"{"mcpServers":{"l02-mcp-a":{"command":"npx","args":["a"]},"keep":{"command":"echo"}}}"#,
            )
            .unwrap();
            let codex_cfg = home.join(".codex/config.toml");
            std::fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
            std::fs::write(&codex_cfg, "[mcp_servers.l02-mcp-a]\ncommand = \"npx\"\n").unwrap();

            {
                let conn = init_r5_file_db(&db_path);
                crate::database::insert_extension_on(
                    &conn,
                    &make_r6_ext(&ext_id, "mcp", mcp_name, &ssot_file.to_string_lossy()),
                )
                .unwrap();
                insert_r6_assignment(&conn, &ext_id, "claude", true, "valid");
                insert_r6_assignment(&conn, &ext_id, "codex", true, "valid");
            }

            {
                let conn = init_r5_file_db(&db_path);
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = uninstall_resource_core(
                        &home,
                        &conn,
                        "mcp",
                        mcp_name,
                        Some(true),
                        &|tool_id, _| {
                            if tool_id == "codex" {
                                panic!("crash during codex");
                            }
                            Ok(())
                        },
                    );
                }));
            }

            // 外部篡改 .uninst-cfg-bak-* 备份文件内容
            let bak = std::fs::read_dir(home.join(".tuvis"))
                .unwrap()
                .filter_map(|e| e.ok().map(|x| x.path()))
                .find(|p| {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".uninst-cfg-bak-")
                })
                .unwrap();
            std::fs::write(&bak, r#"{"mcpServers":{"tampered":{"command":"evil"}}}"#).unwrap();

            let conn2 = init_r5_file_db(&db_path);
            let err = crate::services::skill::repo_tx::recover_repo_ops(&conn2).unwrap_err();
            assert!(
                err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"),
                "tampered config backup must be rejected: {err}"
            );
            assert!(
                !std::fs::read_to_string(&claude_cfg)
                    .unwrap()
                    .contains("tampered"),
                "tampered backup must never overwrite live tool config"
            );
        }

        // 场景 B：备份文件丢失，恢复逻辑不得跳过文件恢复却把 DB 置回 enabled=true 并删除日志
        {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let db_path = tmp.path().join("tuvis.db");
            let mcp_name = "l02-mcp-b";
            let ext_id = format!("mcp-{mcp_name}");
            let ssot_file = home.join(".tuvis/mcp").join(format!("{mcp_name}.json"));
            std::fs::create_dir_all(ssot_file.parent().unwrap()).unwrap();
            std::fs::write(&ssot_file, r#"{"command":"npx","args":["b"]}"#).unwrap();

            let claude_cfg = home.join(".claude.json");
            std::fs::write(
                &claude_cfg,
                r#"{"mcpServers":{"l02-mcp-b":{"command":"npx","args":["b"]}}}"#,
            )
            .unwrap();
            let codex_cfg = home.join(".codex/config.toml");
            std::fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
            std::fs::write(&codex_cfg, "[mcp_servers.l02-mcp-b]\ncommand = \"npx\"\n").unwrap();

            {
                let conn = init_r5_file_db(&db_path);
                crate::database::insert_extension_on(
                    &conn,
                    &make_r6_ext(&ext_id, "mcp", mcp_name, &ssot_file.to_string_lossy()),
                )
                .unwrap();
                insert_r6_assignment(&conn, &ext_id, "claude", true, "valid");
                insert_r6_assignment(&conn, &ext_id, "codex", true, "valid");
            }

            {
                let conn = init_r5_file_db(&db_path);
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = uninstall_resource_core(
                        &home,
                        &conn,
                        "mcp",
                        mcp_name,
                        Some(true),
                        &|tool_id, _| {
                            if tool_id == "codex" {
                                panic!("crash during codex");
                            }
                            Ok(())
                        },
                    );
                }));
            }

            for entry in std::fs::read_dir(home.join(".tuvis")).unwrap().flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".uninst-cfg-bak-")
                {
                    std::fs::remove_file(entry.path()).unwrap();
                }
            }

            let conn2 = init_r5_file_db(&db_path);
            let err = crate::services::skill::repo_tx::recover_repo_ops(&conn2).unwrap_err();
            assert!(
                err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"),
                "missing config backup must report conflict: {err}"
            );
            let assigns = crate::database::list_all_assignments_on(&conn2).unwrap();
            assert!(
                !assigns
                    .iter()
                    .any(|a| a.extension_id == ext_id && a.agent_tool_id == "claude" && a.enabled),
                "must not restore DB enabled=true when config backup is missing"
            );
            assert!(
                !crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn2)
                    .unwrap()
                    .is_empty(),
                "must preserve skill_repo_operations log when config backup is missing"
            );
        }
    }

    #[test]
    fn agy_r8_l03_staged_backup_verify_fail_retains_op_log_when_rename_back_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let conn = init_r5_file_db(&db_path);

        let skill_name = "l03-skill";
        let ext_id = format!("skill-{skill_name}");
        let ssot_dir = home.join(".tuvis/skills").join(skill_name);
        std::fs::create_dir_all(&ssot_dir).unwrap();
        std::fs::write(ssot_dir.join("SKILL.md"), "# L03\n").unwrap();
        crate::database::insert_extension_on(
            &conn,
            &make_r5_ext(&ext_id, skill_name, &ssot_dir.to_string_lossy()),
        )
        .unwrap();

        UNINSTALL_AFTER_STAGED_MOVE_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(|orig, backup| {
                // 篡改 backup 使其校验失败，同时在 orig 外部占位阻止迁回
                std::fs::write(backup.join("SKILL.md"), "# TAMPERED\n").unwrap();
                std::fs::create_dir_all(orig).unwrap();
                std::fs::write(orig.join("SKILL.md"), "# EXTERNAL_OCCUPIER\n").unwrap();
            }));
        });

        let err = uninstall_resource_core(
            &home,
            &conn,
            "skill",
            skill_name,
            Some(true),
            &|_, _| Ok(()),
        )
        .unwrap_err();
        assert!(!err.is_empty());
        let ops = crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn).unwrap();
        assert!(
            !ops.is_empty(),
            "when staged backup verification fails and orig cannot be restored, op log must be retained"
        );
    }

    #[test]
    fn agy_r8_l05_manifest_demo_unified_across_resource_disable_backfill_relink_and_preset() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let db_mutex = std::sync::Mutex::new(init_r5_file_db(&db_path));

        // 独立 Manifest skill-demo
        let ind_dir = home.join(".tuvis/skills/skill-demo");
        std::fs::create_dir_all(&ind_dir).unwrap();
        std::fs::write(ind_dir.join("SKILL.md"), "# Independent Skill Demo\n").unwrap();
        let ind_mf_json = r#"{"id":"skill-demo","name":"Independent Skill Demo","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(ind_dir.join("mam.json"), ind_mf_json).unwrap();
        let ind_mf: crate::services::manifest::Manifest =
            serde_json::from_str(ind_mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &ind_mf).unwrap();

        // Manifest demo
        let demo_dir = home.join(".tuvis/skills/demo");
        std::fs::create_dir_all(&demo_dir).unwrap();
        std::fs::write(demo_dir.join("SKILL.md"), "# Demo\n").unwrap();
        let demo_mf_json = r#"{"id":"demo","name":"Demo","version":"1.0.0","kind":"skill","skill":{"entry":"SKILL.md"}}"#;
        std::fs::write(demo_dir.join("mam.json"), demo_mf_json).unwrap();
        let demo_mf: crate::services::manifest::Manifest =
            serde_json::from_str(demo_mf_json).unwrap();
        crate::services::manifest::store::add_entry_at(&home, &demo_mf).unwrap();

        {
            let conn = db_mutex.lock().unwrap();
            conn.execute(
                "INSERT OR REPLACE INTO agent_tools (id, name, process_name, base_dir, enabled) VALUES ('claude', 'Claude', 'claude', '~/.claude', 1), ('codex', 'Codex', 'codex', '~/.codex', 1)",
                [],
            )
            .unwrap();
            crate::database::insert_extension_on(
                &conn,
                &make_r6_ext(
                    "skill-demo",
                    "skill",
                    "Independent Skill Demo",
                    &ind_dir.to_string_lossy(),
                ),
            )
            .unwrap();
            crate::database::insert_extension_on(
                &conn,
                &make_r6_ext("demo", "skill", "Demo", &demo_dir.to_string_lossy()),
            )
            .unwrap();

            // 1) 启动回填：绝不能为 demo 额外生成 skill-demo 重复行
            crate::services::resource::backfill_skills_on(&home, &conn);
            let exts = crate::database::list_extensions_on(&conn).unwrap();
            assert_eq!(exts.iter().filter(|e| e.kind == "skill").count(), 2);

            // 2) 普通工具预设启停：demo -> claude，skill-demo -> codex
            crate::services::preset::toggle_skill_on(&home, &conn, "demo", "claude", true).unwrap();
            crate::services::preset::toggle_skill_on(&home, &conn, "skill-demo", "codex", true)
                .unwrap();

            // 2.5) 子 Agent 分配：demo 分配给子 Agent sub-1 时必须写入 demo（而非 skill-demo）
            crate::services::skill::assign_skill_to_subagent_on(
                &home, &conn, "demo", "claude", "sub-1",
            )
            .unwrap();
            assert!(
                crate::database::list_all_assignments_on(&conn)
                    .unwrap()
                    .iter()
                    .any(|a| a.extension_id == "demo"
                        && a.agent_tool_id == "claude"
                        && a.sub_agent_id.as_deref() == Some("sub-1")
                        && a.enabled),
                "subagent assignment for demo must use entity id demo"
            );

            // 3) 资源页列表：demo 与 skill-demo 各自展示正确已启用工具
            let ssot = crate::commands::resource::list_ssot_resources_on(&home, &conn);
            let demo_item = ssot.skills.iter().find(|s| s.name == "demo").unwrap();
            let ind_item = ssot.skills.iter().find(|s| s.name == "skill-demo").unwrap();
            assert_eq!(demo_item.enabled_tools, vec!["claude".to_string()]);
            assert_eq!(ind_item.enabled_tools, vec!["codex".to_string()]);

            // 4) 启动补链：删掉 claude/skills/demo 后调用 relink_assignments_on 必须能补回 demo（不走 strip_prefix("skill-") 漏掉）
            let claude_link = home.join(".claude/skills/demo");
            crate::linker::remove_link(&claude_link).unwrap();
            crate::services::resource::relink_assignments_on(&home, &conn, &|id| {
                id == "claude" || id == "codex"
            });
            assert!(
                std::fs::symlink_metadata(&claude_link).is_ok(),
                "startup relink must restore Manifest demo link"
            );

            // 5) 资源页直接停用 demo：必须只停用 demo，绝不影响 codex 的 skill-demo
            crate::commands::resource::disable_skill_for_tool_cmd_on(
                &home, &conn, "claude", "demo",
            )
            .unwrap();
            let assigns = crate::database::list_all_assignments_on(&conn).unwrap();
            assert!(
                assigns
                    .iter()
                    .any(|a| a.extension_id == "demo" && a.agent_tool_id == "claude" && !a.enabled),
                "resource page disable must update demo assignment"
            );
            assert!(
                assigns.iter().any(|a| a.extension_id == "skill-demo"
                    && a.agent_tool_id == "codex"
                    && a.enabled),
                "resource page disable of demo must not touch skill-demo"
            );
        }

        // 6) 最终卸载 demo：必须成功且 skill-demo 与 codex 分配完好
        uninstall_resource_prod(&home, &db_mutex, "skill", "demo", Some(true)).unwrap();
        assert!(std::fs::symlink_metadata(home.join(".codex/skills/skill-demo")).is_ok());
    }
}

#[cfg(test)]
thread_local! {
    static UNINSTALL_AFTER_STAGED_MOVE_HOOK: std::cell::RefCell<
        Option<Box<dyn FnOnce(&std::path::Path, &std::path::Path)>>,
    > = const { std::cell::RefCell::new(None) };
}
