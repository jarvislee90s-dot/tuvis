// Skill 管理服务 - 安装、启用、禁用、子 Agent 分配

use crate::database;
use log::info;

pub mod repo_tx;

/// 安装 skill 到全局仓库
pub fn install_skill(
    source_path: &str,
    name: &str,
    overwrite: bool,
) -> Result<crate::services::resource::antigravity::actions::SyncReport, String> {
    let _guard = crate::services::resource::antigravity::actions::lock_skill_mutations();
    let source = std::path::Path::new(source_path);
    if !source.exists() {
        return Err(format!(
            "LINKER_SOURCE_MISSING: 源路径不存在: {}",
            source_path
        ));
    }
    let normalized = name.replace('\\', "/");
    let home = dirs::home_dir().unwrap_or_default();
    let conn = database::connection::DB
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let ext_id = format!("skill-{normalized}");
    let ext = database::ExtensionRecord {
        id: ext_id,
        kind: "skill".to_string(),
        name: normalized.clone(),
        description: None,
        source_path: source_path.to_string(),
        source_url: None,
        version: None,
        tags: None,
        suite: None,
        source_tool: None,
        is_native: false,
    };
    let outcome = repo_tx::install_skill_package(
        &home,
        &conn,
        repo_tx::RepoSkillInstallArgs {
            source_dir: source,
            rel_name: &normalized,
            overwrite,
            manifest: None,
            ext,
            sync_if_changed: true,
        },
    )?;
    info!("Skill 安装到全局仓库: {}", name);
    Ok(outcome.sync_report)
}

/// 为工具启用 skill（创建 Layer 2 symlink）。
/// 派发拍平（用户裁决 2026-09-17）：工具目录侧目标一律按拍平名
/// （linker::dispatch_target），source/账本侧保持嵌套规范名
pub(crate) fn resolve_skill_entity_id_from_exts(
    home: &std::path::Path,
    exts: &[database::ExtensionRecord],
    skill_name: &str,
) -> String {
    let repo_skill = home.join(".tuvis").join("skills").join(skill_name);
    let repo_norm = repo_skill.to_string_lossy().replace('\\', "/");
    if let Some(found) = exts.iter().find(|e| {
        e.kind == "skill" && (e.source_path.replace('\\', "/") == repo_norm || e.id == skill_name)
    }) {
        return found.id.clone();
    }
    let mf_path = repo_skill.join("mam.json");
    if let Ok(raw) = std::fs::read_to_string(mf_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                if !id.trim().is_empty() {
                    return id.to_string();
                }
            }
        }
    }
    format!("skill-{}", skill_name)
}

pub(crate) fn resolve_skill_entity_id_on(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    skill_name: &str,
) -> String {
    let exts = database::list_extensions_on(conn).unwrap_or_default();
    resolve_skill_entity_id_from_exts(home, &exts, skill_name)
}

fn get_tool_skill_dir_at(home: &std::path::Path, tool_id: &str) -> Option<std::path::PathBuf> {
    let adapter = crate::adapter::adapter_by_id(tool_id)?;
    let raw = adapter.skill_dirs().into_iter().next()?;
    Some(crate::services::mcp::rebase_home_path(&raw, home))
}

pub fn enable_skill_for_tool(skill_name: &str, tool_id: &str) -> Result<(), String> {
    let home = dirs::home_dir().unwrap_or_default();
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|e| format!("DB_LOCK_FAIL: 获取数据库锁失败: {e}"))?;
    enable_skill_for_tool_on(&home, &conn, skill_name, tool_id)
}

pub(crate) fn enable_skill_for_tool_on(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    skill_name: &str,
    tool_id: &str,
) -> Result<(), String> {
    if tool_id == "antigravity" {
        return Err(
            "ANTIGRAVITY_DEDICATED_IPC: Antigravity skill uses dedicated deployment".to_string(),
        );
    }
    let repo_dir = home.join(".tuvis").join("skills");
    let flat = crate::linker::dispatch_name(skill_name);
    if flat != skill_name && repo_dir.join(&flat).exists() {
        return Err(format!(
            "SKILL_FLATTEN_CONFLICT: 拍平名与现有技能冲突：{} 的派发名 {} 已被仓库内另一平铺技能占用",
            skill_name, flat
        ));
    }

    if !skill_name.contains('/') {
        if let Some(tool_skill_dir) = get_tool_skill_dir_at(home, tool_id) {
            let tool_target = crate::linker::dispatch_target(&tool_skill_dir, skill_name);
            if tool_target.is_symlink() {
                let occupied_by_other = match (
                    tool_target.canonicalize(),
                    repo_dir.join(skill_name).canonicalize(),
                ) {
                    (Ok(existing), Ok(want)) => existing != want,
                    _ => false,
                };
                if occupied_by_other {
                    return Err(format!(
                        "SKILL_FLATTEN_LINK_TAKEN: 拍平名冲突：{} 已被另一技能的链接占用（如嵌套技能的拍平链接），请先停用占用该名字的技能",
                        tool_target.display()
                    ));
                }
            }
        }
    }

    if let Some(tool_skill_dir) = get_tool_skill_dir_at(home, tool_id) {
        let tool_target = crate::linker::dispatch_target(&tool_skill_dir, skill_name);
        if tool_target.is_dir()
            && !tool_target.is_symlink()
            && crate::adapter::is_builtin_native_skill(tool_id, skill_name, &tool_target)
        {
            return Err(format!(
                "SKILL_BUILTIN_READONLY: 工具内建技能，不可操作: {}",
                tool_target.display()
            ));
        }
    }

    let layer2_path = crate::linker::layer2::link_skill_to_layer2_at(home, skill_name, tool_id)?;

    if let Some(tool_skill_dir) = get_tool_skill_dir_at(home, tool_id) {
        let _ = std::fs::create_dir_all(&tool_skill_dir);
        let tool_target = crate::linker::dispatch_target(&tool_skill_dir, skill_name);
        let mut should_create_tool_link = true;
        if tool_target.exists() || tool_target.is_symlink() {
            let repo_skill = repo_dir.join(skill_name);
            let reaches_ssot = !tool_target.is_symlink()
                && tool_target.canonicalize().ok() == repo_skill.canonicalize().ok();
            if reaches_ssot {
                should_create_tool_link = false;
            } else if !tool_target.is_symlink() && tool_target.is_dir() {
                if !crate::linker::dir_contents_equal(&tool_target, &repo_skill) {
                    return Err(format!(
                        "SKILL_DIR_DIRTY: {} 为真实目录且与共享仓库内容不一致，已拒绝替换为链接（防止覆盖本地修改）；如需纳管请先在资源面板处理同名技能",
                        tool_target.display()
                    ));
                }
                let _ = crate::linker::remove_link(&tool_target);
            } else {
                let _ = crate::linker::remove_link(&tool_target);
            }
        }
        if should_create_tool_link {
            crate::linker::create_link(&layer2_path, &tool_target)?;
        }
    }

    let ext_id = resolve_skill_entity_id_on(home, conn, skill_name);
    database::upsert_assignment_on(conn, &ext_id, tool_id, true, "valid")?;
    info!(
        "Skill {} 已为 {} 启用（Layer 2，entity={}）",
        skill_name, tool_id, ext_id
    );
    Ok(())
}

/// 为工具禁用 skill（移除 Layer 2 symlink + 工具目录 symlink）。
/// 工具目录目标按拍平名定位（与 enable 同口径）
pub fn disable_skill_for_tool(skill_name: &str, tool_id: &str) -> Result<(), String> {
    let home = dirs::home_dir().unwrap_or_default();
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|e| format!("DB_LOCK_FAIL: 获取数据库锁失败: {e}"))?;
    disable_skill_for_tool_on(&home, &conn, skill_name, tool_id)
}

pub(crate) fn disable_skill_for_tool_on(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    skill_name: &str,
    tool_id: &str,
) -> Result<(), String> {
    if tool_id == "antigravity" {
        return Err(
            "ANTIGRAVITY_DEDICATED_IPC: Antigravity skill uses dedicated deployment".to_string(),
        );
    }
    let ext_id = resolve_skill_entity_id_on(home, conn, skill_name);
    if crate::database::is_tool_resident_on(conn, tool_id, &ext_id) {
        return Err(format!(
            "SKILL_RESIDENT_CONFLICT: skill {} 是 {} 的常驻资源，先关闭常驻再停用",
            skill_name, tool_id
        ));
    }
    if let Some(tool_skill_dir) = get_tool_skill_dir_at(home, tool_id) {
        let tool_target = crate::linker::dispatch_target(&tool_skill_dir, skill_name);
        if tool_target.is_dir()
            && !tool_target.is_symlink()
            && crate::adapter::is_builtin_native_skill(tool_id, skill_name, &tool_target)
        {
            return Err(format!(
                "SKILL_BUILTIN_READONLY: 工具内建技能，不可操作: {}",
                tool_target.display()
            ));
        }
    }
    if let Some(tool_skill_dir) = get_tool_skill_dir_at(home, tool_id) {
        let tool_target = crate::linker::dispatch_target(&tool_skill_dir, skill_name);
        crate::linker::remove_link(&tool_target)?;
    }
    crate::linker::layer3::cleanup_layer3_on_tool_disable_at(home, skill_name, tool_id)?;
    crate::linker::layer2::unlink_skill_from_layer2_at(home, skill_name, tool_id)?;

    database::upsert_assignment_on(conn, &ext_id, tool_id, false, "missing")?;
    info!(
        "Skill {} 已为 {} 禁用（entity={}）",
        skill_name, tool_id, ext_id
    );
    Ok(())
}

/// 检查 skill 是否在工具级范围内
pub fn is_skill_in_tool_range(skill_name: &str, tool_id: &str) -> bool {
    let home = dirs::home_dir().unwrap_or_default();
    let Ok(conn) = crate::database::connection::DB.lock() else {
        return false;
    };
    is_skill_in_tool_range_on(&home, &conn, skill_name, tool_id)
}

pub(crate) fn is_skill_in_tool_range_on(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    skill_name: &str,
    tool_id: &str,
) -> bool {
    let ext_id = resolve_skill_entity_id_on(home, conn, skill_name);
    let assignments = crate::database::list_all_assignments_on(conn).unwrap_or_default();
    assignments
        .iter()
        .any(|a| a.agent_tool_id == tool_id && a.extension_id == ext_id && a.enabled)
}

/// 为子 Agent 分配 skill（带约束检查，走 Layer 3）
pub fn assign_skill_to_subagent(
    skill_name: &str,
    tool_id: &str,
    sub_agent_id: &str,
) -> Result<(), String> {
    let home = dirs::home_dir().unwrap_or_default();
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|e| format!("DB_LOCK_FAIL: 获取数据库锁失败: {e}"))?;
    assign_skill_to_subagent_on(&home, &conn, skill_name, tool_id, sub_agent_id)
}

pub(crate) fn assign_skill_to_subagent_on(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    skill_name: &str,
    tool_id: &str,
    sub_agent_id: &str,
) -> Result<(), String> {
    if tool_id == "antigravity" {
        return Err(
            "ANTIGRAVITY_DEDICATED_IPC: Antigravity skill uses dedicated deployment".to_string(),
        );
    }
    if !is_skill_in_tool_range_on(home, conn, skill_name, tool_id) {
        return Err(format!(
            "SKILL_NOT_TOOL_ENABLED: Skill {} 未在 {} 的工具级分配中启用，无法分配给子 Agent",
            skill_name, tool_id
        ));
    }

    let adapter = crate::adapter::adapter_by_id(tool_id)
        .ok_or_else(|| format!("CONTENT_UNKNOWN_TOOL: 未知工具: {}", tool_id))?;

    let has_subagent_dir = adapter.subagent_dir().is_some();

    if has_subagent_dir {
        let layer2_dir = home.join(".tuvis").join("active").join(tool_id);
        let layer2_path = crate::linker::dispatch_target(&layer2_dir, skill_name);
        if !layer2_path.exists() {
            return Err(format!(
                "LINKER_SKILL_NOT_ENABLED: Skill {} 未在工具 {} 中启用（Layer 2 不存在）",
                skill_name, tool_id
            ));
        }
        let l3_dir = home
            .join(".tuvis")
            .join("active")
            .join(tool_id)
            .join(sub_agent_id);
        std::fs::create_dir_all(&l3_dir)
            .map_err(|e| format!("LINKER_ACTIVE_DIR_FAIL: 创建 Layer 3 激活目录失败: {e}"))?;
        let layer3_path = crate::linker::dispatch_target(&l3_dir, skill_name);
        crate::linker::create_link(&layer2_path, &layer3_path)?;
        if let Some(raw_dir) = adapter.skill_dirs().into_iter().next() {
            let skill_dir = crate::services::mcp::rebase_home_path(&raw_dir, home);
            let subagent_dir = skill_dir.join("subagents").join(sub_agent_id);
            let _ = std::fs::create_dir_all(&subagent_dir);
            let tool_target = crate::linker::dispatch_target(&subagent_dir, skill_name);
            if tool_target.exists() || tool_target.is_symlink() {
                let _ = crate::linker::remove_link(&tool_target);
            }
            crate::linker::create_link(&layer3_path, &tool_target)?;
        }
    }

    let ext_id = resolve_skill_entity_id_on(home, conn, skill_name);
    crate::database::upsert_assignment_with_subagent_on(
        conn,
        &ext_id,
        tool_id,
        sub_agent_id,
        true,
        if has_subagent_dir { "valid" } else { "ui-only" },
    )?;
    info!(
        "Skill {} 已分配给子 Agent {}（{}，entity={}）",
        skill_name,
        sub_agent_id,
        if has_subagent_dir {
            "Layer 3"
        } else {
            "UI-only"
        },
        ext_id
    );
    Ok(())
}
