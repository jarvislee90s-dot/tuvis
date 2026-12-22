//! Antigravity P1 专用资源 IPC。
//!
//! 前端只提交发现/仓库 ID、作用域与修订号；目标路径由后端按 home 与已登记对象解析，
//! 不接受任意路径。通用补链/清理/打开目录等旧 IPC 已在该工具族上拒绝。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::services::mcp::antigravity as ag_mcp;
use crate::services::resource::antigravity::{self as ag, actions::Action};

#[tauri::command]
pub async fn list_antigravity_instances(
) -> Result<Vec<crate::services::antigravity_remote::Instance>, String> {
    tauri::async_runtime::spawn_blocking(crate::services::antigravity_remote::list)
        .await
        .map_err(|_| "unavailable".to_owned())?
        .map_err(str::to_owned)
}

#[tauri::command]
pub async fn change_antigravity_target(
    pid: u32,
    generation: u64,
    url: Option<String>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::services::antigravity_remote::change(pid, generation, url)
    })
    .await
    .map_err(|_| "unavailable".to_owned())?
    .map_err(str::to_owned)
}

#[tauri::command]
pub async fn refresh_antigravity_quota() -> Result<crate::services::antigravity_quota::Quota, String>
{
    crate::services::antigravity_quota::refresh()
        .await
        .map_err(str::to_owned)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListAntigravityArgs {
    /// 后端已登记的项目对象 ID（不接受前端任意目标路径）。
    #[serde(default)]
    pub project_id: Option<String>,
}

#[tauri::command]
pub fn list_antigravity_projects(
) -> Result<Vec<crate::database::dao::antigravity::ProjectRecord>, String> {
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    crate::database::dao::antigravity::list_projects_conn(&conn).map_err(|e| e.to_string())
}

fn register_project_path(
    path: &str,
) -> Result<crate::database::dao::antigravity::ProjectRecord, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("ANTIGRAVITY_ENTRY_UNSAFE: empty project path".into());
    }
    let resolved = std::fs::canonicalize(trimmed)
        .map_err(|e| format!("ANTIGRAVITY_ENTRY_NOT_FOUND: project path invalid: {e}"))?;
    if !resolved.is_dir() || resolved.is_symlink() {
        return Err("ANTIGRAVITY_ENTRY_UNSAFE: project must be a plain directory".into());
    }
    let name = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("project")
        .to_string();
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    crate::database::dao::antigravity::register_project_conn(
        &conn,
        &resolved.to_string_lossy(),
        &name,
    )
    .map_err(|e| e.to_string())
}

/// 用户明确选择项目目录并在同一次 IPC 中登记为后端项目对象；
/// 不再暴露任意路径登记命令，列表接口只接受已登记 projectId。
#[tauri::command]
pub async fn select_antigravity_project(
    app: tauri::AppHandle,
) -> Result<Option<crate::database::dao::antigravity::ProjectRecord>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked =
        tauri::async_runtime::spawn_blocking(move || app.dialog().file().blocking_pick_folder())
            .await
            .map_err(|e| format!("ANTIGRAVITY_ENTRY_NOT_FOUND: project picker failed: {e}"))?;
    let Some(folder) = picked else {
        return Ok(None);
    };
    let path = folder
        .into_path()
        .map_err(|e| format!("ANTIGRAVITY_ENTRY_UNSAFE: project picker path invalid: {e}"))?;
    register_project_path(&path.to_string_lossy()).map(Some)
}

#[tauri::command]
pub fn list_antigravity_resources(
    args: Option<ListAntigravityArgs>,
) -> Result<ag::AntigravityResources, String> {
    let home =
        dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME: cannot resolve home".to_string())?;
    let project_id = args
        .and_then(|a| a.project_id)
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());
    let project = if let Some(id) = project_id {
        let conn = crate::database::connection::DB
            .lock()
            .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
        let rec = crate::database::dao::antigravity::get_project_conn(&conn, &id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "ANTIGRAVITY_ENTRY_NOT_FOUND: project id not registered".to_string())?;
        Some(std::path::PathBuf::from(rec.path))
    } else {
        None
    };
    ag::list_resources(&home, project.as_deref())
}

#[tauri::command]
pub fn change_antigravity_skill(
    action: Action,
) -> Result<crate::services::resource::antigravity::actions::SyncReport, String> {
    crate::services::tool_settings::ensure_tool_enabled("antigravity")?;
    crate::services::resource::antigravity::actions::execute_action_prod(action)
}

#[tauri::command]
pub fn list_antigravity_mcp() -> Result<serde_json::Value, String> {
    let home = dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME".to_string())?;
    let (locked, recoveries) = {
        let conn = crate::database::connection::DB
            .lock()
            .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
        let locked =
            crate::services::resource::antigravity::preset::has_active_mcp_base_conn(&conn)?;
        let recoveries = crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"))?;
        (locked, recoveries)
    };
    let (servers, revision) = ag_mcp::read_snapshot(&ag_mcp::config_path(&home))?;
    Ok(serde_json::json!({
        "servers": servers,
        "revision": revision,
        "lockedByPreset": locked,
        "manualRecoveries": recoveries,
    }))
}

#[tauri::command]
pub fn list_antigravity_mcp_manual_recoveries(
) -> Result<Vec<crate::database::dao::antigravity::McpManualRecoveryRecord>, String> {
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"))
}

#[tauri::command]
pub fn migrate_legacy_antigravity_mcp_recoveries(
    items: Vec<crate::database::dao::antigravity::McpManualRecoveryRecord>,
) -> Result<Vec<crate::database::dao::antigravity::McpManualRecoveryRecord>, String> {
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    if !items.is_empty() {
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: tx begin failed: {e}"))?;
        for mut item in items {
            if item.recovery_key.is_empty() {
                item.recovery_key = crate::database::dao::antigravity::make_mcp_manual_recovery_key(
                    &item.target,
                    &item.preserved,
                    &item.reason,
                );
            }
            if item.created_at.is_empty() {
                item.created_at = chrono::Utc::now().to_rfc3339();
            }
            crate::database::dao::antigravity::upsert_mcp_manual_recovery_conn(&tx, &item)
                .map_err(|e| {
                    format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}")
                })?;
        }
        tx.commit()
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: tx commit failed: {e}"))?;
    }
    crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"))
}

pub(crate) fn confirm_antigravity_mcp_manual_recovery_with(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    expected_revision: Option<&str>,
    expected_keys: Option<&[String]>,
) -> Result<serde_json::Value, String> {
    let exp_rev = expected_revision
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "ANTIGRAVITY_MCP_REVISION_REQUIRED: 必须提供已核对的正式 MCP 配置版本".to_string()
        })?;
    let keys = expected_keys
        .filter(|k| !k.is_empty())
        .ok_or_else(|| "ANTIGRAVITY_MCP_KEYS_REQUIRED: 必须提供已核对的恢复记录集合".to_string())?;
    let key_set: std::collections::HashSet<&str> = keys
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if key_set.is_empty() {
        return Err("ANTIGRAVITY_MCP_KEYS_REQUIRED: 必须提供非空恢复记录集合".into());
    }

    let (servers, revision) = ag_mcp::read_snapshot(&ag_mcp::config_path(home))?;
    if !revision.exists {
        return Err("ANTIGRAVITY_MCP_MISSING: 正式 MCP 配置文件不存在，已保留人工恢复锁".into());
    }
    if revision.sha256 != exp_rev {
        return Err(
            "ANTIGRAVITY_MCP_REVISION_CONFLICT: 正式 MCP 配置版本已变化，请重新核对并重读配置"
                .into(),
        );
    }

    let existing = crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"))?;
    if existing.len() != key_set.len() {
        return Err(
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: 待核对恢复记录集合已变化，请重新核对".into(),
        );
    }
    for r in &existing {
        let expected_token = if r.revision_tag.is_some() || !r.created_at.is_empty() {
            format!(
                "{}@{}@{}",
                r.recovery_key,
                r.revision_tag.as_deref().unwrap_or(""),
                r.created_at
            )
        } else {
            r.recovery_key.clone()
        };
        if !key_set.contains(expected_token.as_str()) {
            return Err(
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: 确认过程中发现恢复记录新增或版本更新，已保持锁定"
                    .into(),
            );
        }
    }

    let locked = crate::services::resource::antigravity::preset::has_active_mcp_base_conn(conn)?;

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: tx begin failed: {e}"))?;
    for r in &existing {
        let deleted = tx
            .execute(
                "DELETE FROM antigravity_mcp_manual_recoveries WHERE recovery_key = ?1",
                [r.recovery_key.as_str()],
            )
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: delete recovery failed: {e}"))?;
        if deleted != 1 {
            return Err(
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: 恢复记录数量校验失败，已保持锁定".into(),
            );
        }
    }
    let remaining = crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&tx)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"))?;
    if !remaining.is_empty() {
        return Err(
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: 确认过程中新增了冲突记录，已回滚解锁".into(),
        );
    }
    tx.commit()
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: tx commit failed: {e}"))?;

    Ok(serde_json::json!({
        "servers": servers,
        "revision": revision,
        "lockedByPreset": locked,
        "manualRecoveries": [],
    }))
}

#[tauri::command]
pub fn confirm_antigravity_mcp_manual_recovery(
    expected_revision: Option<String>,
    expected_keys: Option<Vec<String>>,
) -> Result<serde_json::Value, String> {
    let _guard = crate::services::resource::antigravity::actions::lock_skill_mutations();
    let home = dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME".to_string())?;
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    confirm_antigravity_mcp_manual_recovery_with(
        &home,
        &conn,
        expected_revision.as_deref(),
        expected_keys.as_deref(),
    )
}

fn ensure_mcp_change_allowed_conn(conn: &rusqlite::Connection) -> Result<(), String> {
    crate::services::tool_settings::ensure_tool_enabled_conn(conn, "antigravity")?;
    let recoveries = crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: database read failed: {e}"))?;
    if !recoveries.is_empty() {
        return Err(
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED: unresolved MCP manual recovery; check preserved files and re-read config first"
                .into(),
        );
    }
    if crate::services::resource::antigravity::preset::has_unfinished_preset_step(conn)? {
        return Err(
            "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset rollback requires recovery first; zero writes"
                .into(),
        );
    }
    if crate::database::dao::antigravity::get_toggle_job_conn(conn)
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Err(
            "ANTIGRAVITY_TOOL_TOGGLE_PENDING: unfinished tool toggle requires recovery first; zero writes"
                .into(),
        );
    }
    if crate::services::resource::antigravity::preset::has_active_mcp_base_conn(conn)? {
        return Err(
            "ANTIGRAVITY_MCP_PRESET_LOCKED: active preset manages MCP; restore default preset before editing"
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn change_antigravity_mcp_with(
    home: &std::path::Path,
    conn: &rusqlite::Connection,
    op: ag_mcp::McpOp,
    revision: ag_mcp::McpFileRevision,
) -> Result<ag_mcp::McpFileRevision, String> {
    ensure_mcp_change_allowed_conn(conn)?;
    let path = ag_mcp::config_path(home);
    let target_str = path.to_string_lossy().to_string();
    let intent_key = crate::database::dao::antigravity::make_mcp_manual_recovery_key(
        &target_str,
        "",
        "pending_write_intent",
    );
    crate::database::dao::antigravity::upsert_mcp_manual_recovery_conn(
        conn,
        &crate::database::dao::antigravity::McpManualRecoveryRecord {
            recovery_key: intent_key.clone(),
            target: target_str,
            preserved: String::new(),
            reason: "pending_write_intent".into(),
            revision_tag: Some(revision.sha256.clone()),
            created_at: chrono::Utc::now().to_rfc3339(),
        },
    )
    .map_err(|e| {
        format!("ANTIGRAVITY_DATABASE_READ_FAIL: 持久化 MCP 写入意图失败，已中止交换: {e}")
    })?;

    match ag_mcp::write_config(&path, &revision, &op) {
        Ok(rev) => {
            crate::database::dao::antigravity::delete_mcp_manual_recovery_by_key_conn(
                conn,
                &intent_key,
            )
            .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: 清理 MCP 写入意图失败: {e}"))?;
            Ok(rev)
        }
        Err(err) => {
            if err.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:") {
                match crate::database::dao::antigravity::record_manual_recovery_from_error_conn(
                    conn,
                    &err,
                    Some(&revision.sha256),
                ) {
                    Ok(n) if n > 0 => {
                        let _ = crate::database::dao::antigravity::delete_mcp_manual_recovery_by_key_conn(
                            conn,
                            &intent_key,
                        );
                        Err(err)
                    }
                    Ok(_) => Err(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 未解析到人工恢复记录，已保留待核对锁; {err}"
                    )),
                    Err(db_err) => Err(format!(
                        "ANTIGRAVITY_DATABASE_READ_FAIL: 持久化人工恢复记录失败（已保留待核对锁）: {db_err}; {err}"
                    )),
                }
            } else {
                let _ = crate::database::dao::antigravity::delete_mcp_manual_recovery_by_key_conn(
                    conn,
                    &intent_key,
                );
                Err(err)
            }
        }
    }
}

#[tauri::command]
pub fn change_antigravity_mcp(
    op: ag_mcp::McpOp,
    revision: ag_mcp::McpFileRevision,
) -> Result<ag_mcp::McpFileRevision, String> {
    let _guard = crate::services::resource::antigravity::actions::lock_skill_mutations();
    let home = dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME".to_string())?;
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    change_antigravity_mcp_with(&home, &conn, op, revision)
}

/// 启动/重扫只报告漂移与恢复未完成的自有事务；不自动重建缺失受管目标。
#[tauri::command]
pub fn check_antigravity_deployments() -> Result<Vec<String>, String> {
    let _guard = crate::services::resource::antigravity::actions::lock_skill_mutations();
    let home = dirs::home_dir().ok_or_else(|| "ANTIGRAVITY_NO_HOME".to_string())?;
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    let enabled =
        crate::database::dao::agent_tool::get_tool_enabled_checked_conn(&conn, "antigravity")?;
    ag::actions::scan_deployments_report(&home, &conn, enabled)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityPresetScopes {
    pub scopes: BTreeMap<String, String>,
}

#[tauri::command]
pub fn list_antigravity_cleanup_warnings(
) -> Result<Vec<crate::services::resource::antigravity::deploy::CleanupWarning>, String> {
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    crate::database::dao::antigravity::list_cleanup_warnings_conn(&conn)
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: cleanup warnings read failed: {e}"))
}

#[tauri::command]
pub fn dismiss_antigravity_cleanup_warnings(keys: Option<Vec<String>>) -> Result<(), String> {
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    crate::database::dao::antigravity::dismiss_cleanup_warnings_conn(&conn, keys.as_deref())
        .map_err(|e| {
            format!("ANTIGRAVITY_DATABASE_READ_FAIL: cleanup warnings dismiss failed: {e}")
        })
}

#[tauri::command]
pub fn list_antigravity_preset_scopes(
    preset_id: String,
) -> Result<AntigravityPresetScopes, String> {
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    let list = crate::database::dao::antigravity::list_preset_scopes_conn(&conn, &preset_id)
        .map_err(|e| e.to_string())?;
    Ok(AntigravityPresetScopes {
        scopes: list.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_project_args_reject_arbitrary_path() {
        assert!(
            serde_json::from_str::<ListAntigravityArgs>(r#"{"projectPath":"/tmp/x"}"#).is_err(),
            "前端不得提交任意项目路径"
        );
        assert!(serde_json::from_str::<ListAntigravityArgs>(r#"{"projectId":"p1"}"#).is_ok());
        assert!(serde_json::from_str::<ListAntigravityArgs>(r#"{}"#).is_ok());
    }

    #[test]
    fn agy_f5_mcp_change_locked_only_when_mcp_base_active() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::antigravity::ensure_tables_conn(&conn).unwrap();
        crate::database::dao::agent_tool::ensure_tool_rows_conn(&conn).unwrap();
        // 初始允许编辑
        assert!(ensure_mcp_change_allowed_conn(&conn).is_ok());
        // 纯 Skill 预设基底（无 base_mcp）仍允许编辑
        crate::database::dao::base_snapshot::save_base_snapshot_conn(
            &conn,
            "antigravity",
            Some("p-skill-only"),
            &[],
        )
        .unwrap();
        assert!(ensure_mcp_change_allowed_conn(&conn).is_ok());
        // 含 MCP 预设生效（存在 base_mcp）时拒绝编辑
        crate::database::dao::antigravity::save_base_mcp_conn(
            &conn,
            &crate::database::dao::antigravity::BaseMcpRecord {
                tool_id: "antigravity".into(),
                original_existed: true,
                original_sha: "sha1".into(),
                backup_path: None,
                applied_sha: "sha2".into(),
            },
        )
        .unwrap();
        let err = ensure_mcp_change_allowed_conn(&conn).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_MCP_PRESET_LOCKED"), "{err}");
        // 恢复默认后删除 base_mcp，解除限制
        crate::database::dao::antigravity::delete_base_mcp_conn(&conn, "antigravity").unwrap();
        assert!(ensure_mcp_change_allowed_conn(&conn).is_ok());
    }

    fn init_r5_db(path: &std::path::Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::antigravity::ensure_tables_conn(&conn).unwrap();
        crate::database::dao::agent_tool::ensure_tool_rows_conn(&conn).unwrap();
        conn
    }

    #[test]
    fn agy_r5_i06_manual_recovery_persists_across_db_reopen_and_blocks_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let cfg = ag_mcp::config_path(&home);
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        std::fs::write(&cfg, r#"{"mcpServers":{}}"#).unwrap();

        {
            let conn = init_r5_db(&db_path);
            let n = crate::database::dao::antigravity::record_manual_recovery_from_error_conn(
                &conn,
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=/tmp/mcp.json | preserved=/tmp/mcp.json.bak | reason=concurrent_conflict",
                Some("rev-1"),
            )
            .unwrap();
            assert_eq!(n, 1);
        }

        // 重启后重新打开数据库：恢复记录依然存在且直接调用写 IPC 被拒
        let conn2 = init_r5_db(&db_path);
        let list =
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn2).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].reason, "concurrent_conflict");

        let (_servers, rev) = ag_mcp::read_snapshot(&cfg).unwrap();
        let err = change_antigravity_mcp_with(
            &home,
            &conn2,
            ag_mcp::McpOp::Remove { name: "x".into() },
            rev,
        )
        .unwrap_err();
        assert!(
            err.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
            "{err}"
        );
    }

    #[test]
    fn agy_r5_i06_confirm_reread_failure_and_new_conflict_keep_locked_then_unlock() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let cfg = ag_mcp::config_path(&home);
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        std::fs::write(&cfg, "{corrupt json").unwrap();

        let conn = init_r5_db(&db_path);
        let preserved = tmp.path().join("preserved.bak");
        std::fs::write(&preserved, r#"{"mcpServers":{"keep":{}}}"#).unwrap();
        crate::database::dao::antigravity::record_manual_recovery_from_error_conn(
            &conn,
            &format!(
                "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target={} | preserved={} | reason=r1",
                cfg.display(),
                preserved.display()
            ),
            Some("rev-old"),
        )
        .unwrap();

        // 1) 重读失败时仍然锁定且不删除保留文件
        assert!(confirm_antigravity_mcp_manual_recovery_with(&home, &conn, None, None).is_err());
        assert_eq!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .len(),
            1
        );
        assert!(preserved.is_file());

        // 2) 修复正式配置后，若确认期间出现新冲突记录（expected_keys 不包含新项），仍然拒绝解锁
        std::fs::write(&cfg, r#"{"mcpServers":{"ok":{}}}"#).unwrap();
        let (_s, rev) = ag_mcp::read_snapshot(&cfg).unwrap();
        let first_key = crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
            .unwrap()[0]
            .recovery_key
            .clone();
        crate::database::dao::antigravity::record_manual_recovery_from_error_conn(
            &conn,
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=/tmp/b | preserved=/tmp/b.bak | reason=r2",
            None,
        )
        .unwrap();
        let err = confirm_antigravity_mcp_manual_recovery_with(
            &home,
            &conn,
            Some(&rev.sha256),
            Some(&[first_key]),
        )
        .unwrap_err();
        assert!(
            err.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
            "{err}"
        );

        // 3) 带全量当前 keys 与匹配 revision 确认后，正常清除锁定并可编辑
        let all_keys: Vec<String> =
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .into_iter()
                .map(|r| {
                    if r.revision_tag.is_some() || !r.created_at.is_empty() {
                        format!(
                            "{}@{}@{}",
                            r.recovery_key,
                            r.revision_tag.as_deref().unwrap_or(""),
                            r.created_at
                        )
                    } else {
                        r.recovery_key
                    }
                })
                .collect();
        confirm_antigravity_mcp_manual_recovery_with(
            &home,
            &conn,
            Some(&rev.sha256),
            Some(&all_keys),
        )
        .unwrap();
        assert!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .is_empty()
        );
        assert!(ensure_mcp_change_allowed_conn(&conn).is_ok());
        // 保留文件由用户自行处理，后端绝不擅自删除
        assert!(preserved.is_file());
    }

    #[test]
    fn agy_r6_j08_semicolon_path_and_multi_conflicts_persisted_without_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("测试 目录;A").join("home");
        let db_path = tmp.path().join("tuvis.db");
        let cfg = ag_mcp::config_path(&home);
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        std::fs::write(
            &cfg,
            r#"{"mcpServers":{"secret":{"command":"node","env":{"API_KEY":"sk-secret-token-12345"}}}}"#,
        )
        .unwrap();

        let preserved_1 = cfg.parent().unwrap().join(".mcp_tmp_测试 目录;A_1");
        let preserved_2 = cfg.parent().unwrap().join(".mcp_tmp_测试 目录;A_2");
        let preserved_3 = cfg.parent().unwrap().join(".mcp_tmp_测试 目录;A_3");
        std::fs::write(&preserved_1, r#"{"mcpServers":{"p1":{"command":"a"}}}"#).unwrap();
        std::fs::write(&preserved_2, r#"{"mcpServers":{"p2":{"command":"b"}}}"#).unwrap();
        std::fs::write(&preserved_3, r#"{"mcpServers":{"p3":{"command":"c"}}}"#).unwrap();

        let conn = init_r5_db(&db_path);

        // 1) 普通 MCP 写入冲突：路径含中文、空格与分号 `测试 目录;A`
        let err_single = format!(
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target={} | preserved={} | reason=consecutive_concurrent",
            cfg.display(),
            preserved_1.display()
        );
        let n1 = crate::database::dao::antigravity::record_manual_recovery_from_error_conn(
            &conn,
            &err_single,
            Some("rev-semicolon-1"),
        )
        .unwrap();
        assert_eq!(n1, 1, "单条含分号路径的冲突记录必须完整解析并落库");

        // 2) 多条冲突（模拟预设 failures + conflicts 合并或拼接多条 ANTIGRAVITY_MCP_MANUAL_RECOVERY）
        let multi_conflicts = format!(
            "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target={} | preserved={} | reason=first_swap_failed; ANTIGRAVITY_MCP_MANUAL_RECOVERY: target={} | preserved={} | reason=second_swap_failed",
            cfg.display(),
            preserved_2.display(),
            cfg.display(),
            preserved_3.display()
        );
        let n2 = crate::database::dao::antigravity::record_manual_recovery_from_error_conn(
            &conn,
            &multi_conflicts,
            Some("rev-semicolon-2"),
        )
        .unwrap();
        assert_eq!(
            n2, 2,
            "多条冲突（failures + conflicts）必须全部保存，无遗漏"
        );

        let list =
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn).unwrap();
        assert_eq!(list.len(), 3, "全部 3 条冲突记录必须完整落库");
        for rec in &list {
            assert_eq!(
                rec.target,
                cfg.to_string_lossy().as_ref(),
                "target 路径不得被分号截断: {:?}",
                rec.target
            );
            assert!(
                rec.preserved.contains("测试 目录;A"),
                "preserved 路径不得被分号截断: {:?}",
                rec.preserved
            );
        }
        let preserved_set: std::collections::HashSet<&str> =
            list.iter().map(|r| r.preserved.as_str()).collect();
        assert!(preserved_set.contains(preserved_1.to_string_lossy().as_ref()));
        assert!(preserved_set.contains(preserved_2.to_string_lossy().as_ref()));
        assert!(preserved_set.contains(preserved_3.to_string_lossy().as_ref()));

        // 3) 恢复表内禁止保存配置正文、凭据或原始异常正文
        let mut stmt = conn
            .prepare(
                "SELECT recovery_key, target, preserved, reason, revision_tag, created_at FROM antigravity_mcp_manual_recoveries",
            )
            .unwrap();
        let rows: Vec<Vec<String>> = stmt
            .query_map([], |row| {
                Ok(vec![
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    row.get::<_, String>(5)?,
                ])
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for cols in rows {
            for val in cols {
                assert!(
                    !val.contains("sk-secret-token-12345"),
                    "禁止保存凭据: {val}"
                );
                assert!(!val.contains("mcpServers"), "禁止保存配置正文: {val}");
                assert!(
                    !val.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY:"),
                    "禁止保存原始异常正文: {val}"
                );
            }
        }
    }

    #[test]
    fn agy_r6_j08_legacy_serde_payload_deserializes_with_generated_key_and_timestamp() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let cfg = ag_mcp::config_path(&home);
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        std::fs::write(&cfg, r#"{"mcpServers":{}}"#).unwrap();

        let legacy_json =
            r#"{"target":"正式文件","preserved":"留存文件","reason":"first_swap_failed"}"#;
        let mut record: crate::database::dao::antigravity::McpManualRecoveryRecord =
            serde_json::from_str(legacy_json)
                .expect("旧格式（无 recoveryKey 与 createdAt）必须能反序列化成功");

        if record.recovery_key.is_empty() {
            record.recovery_key = crate::database::dao::antigravity::make_mcp_manual_recovery_key(
                &record.target,
                &record.preserved,
                &record.reason,
            );
        }
        if record.created_at.is_empty() {
            record.created_at = chrono::Utc::now().to_rfc3339();
        }
        assert!(!record.recovery_key.is_empty(), "必须生成非空 recoveryKey");
        assert!(!record.created_at.is_empty(), "必须生成非空 createdAt");
        assert_eq!(record.target, "正式文件");
        assert_eq!(record.preserved, "留存文件");
        assert_eq!(record.reason, "first_swap_failed");

        {
            let conn = init_r5_db(&db_path);
            crate::database::dao::antigravity::upsert_mcp_manual_recovery_conn(&conn, &record)
                .unwrap();
        }

        // 重开 SQLite 后可正常回读且仍阻止同文件写入
        let conn2 = init_r5_db(&db_path);
        let list =
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn2).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].recovery_key, record.recovery_key);
        assert_eq!(list[0].created_at, record.created_at);

        let (_servers, rev) = ag_mcp::read_snapshot(&cfg).unwrap();
        let err = change_antigravity_mcp_with(
            &home,
            &conn2,
            ag_mcp::McpOp::Remove { name: "x".into() },
            rev,
        )
        .unwrap_err();
        assert!(
            err.contains("ANTIGRAVITY_MCP_MANUAL_RECOVERY_LOCKED"),
            "{err}"
        );
    }

    #[test]
    fn agy_r6_j09_confirm_rejects_missing_empty_revision_or_keys_and_checks_base_before_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let cfg = ag_mcp::config_path(&home);
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        std::fs::write(&cfg, r#"{"mcpServers":{"srvA":{"command":"npx"}}}"#).unwrap();
        let (_s, rev_a) = ag_mcp::read_snapshot(&cfg).unwrap();

        let conn = init_r5_db(&db_path);
        let key1 = crate::database::dao::antigravity::make_mcp_manual_recovery_key(
            &cfg.to_string_lossy(),
            "/tmp/preserved_a.json",
            "consecutive_concurrent",
        );
        let rec1 = crate::database::dao::antigravity::McpManualRecoveryRecord {
            recovery_key: key1.clone(),
            target: cfg.to_string_lossy().to_string(),
            preserved: "/tmp/preserved_a.json".to_string(),
            reason: "consecutive_concurrent".to_string(),
            revision_tag: Some("tag-1".to_string()),
            created_at: "2026-12-18T01:00:00Z".to_string(),
        };
        crate::database::dao::antigravity::upsert_mcp_manual_recovery_conn(&conn, &rec1).unwrap();

        // 场景 a：省略或传入空 expectedRevision / 空 expectedKeys → 必须拒绝且保留全部恢复记录
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(
                &home,
                &conn,
                None,
                Some(std::slice::from_ref(&key1)),
            )
            .is_err(),
            "省略 expectedRevision 必须被拒绝"
        );
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(
                &home,
                &conn,
                Some(""),
                Some(std::slice::from_ref(&key1)),
            )
            .is_err(),
            "空 expectedRevision 必须被拒绝"
        );
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(&home, &conn, Some(&rev_a.sha256), None)
                .is_err(),
            "省略 expectedKeys 必须被拒绝"
        );
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(
                &home,
                &conn,
                Some(&rev_a.sha256),
                Some(&[]),
            )
            .is_err(),
            "空 expectedKeys 必须被拒绝"
        );
        assert_eq!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .len(),
            1,
            "场景 a 拒绝后必须保留全部恢复记录"
        );

        // 场景 b：正式文件版本在显示 A 后被外改成 B，传入 A 的 expectedRevision 确认 → 拒绝并保留恢复记录
        std::fs::write(&cfg, r#"{"mcpServers":{"srvB":{"command":"node"}}}"#).unwrap();
        let (_s, rev_b) = ag_mcp::read_snapshot(&cfg).unwrap();
        assert_ne!(rev_a.sha256, rev_b.sha256);
        let err_b = confirm_antigravity_mcp_manual_recovery_with(
            &home,
            &conn,
            Some(&rev_a.sha256),
            Some(std::slice::from_ref(&key1)),
        )
        .unwrap_err();
        assert!(
            err_b.contains("ANTIGRAVITY_MCP_REVISION_CONFLICT"),
            "版本外改后传入旧 expectedRevision 必须返回版本冲突: {err_b}"
        );
        assert_eq!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .len(),
            1
        );

        // 场景 c：同键更新（revision_tag/created_at 变化）或新增冲突时传入旧键集合 → 拒绝并保留全部恢复记录
        let rec1_updated = crate::database::dao::antigravity::McpManualRecoveryRecord {
            revision_tag: Some("tag-2".to_string()),
            created_at: "2026-12-18T02:00:00Z".to_string(),
            ..rec1.clone()
        };
        crate::database::dao::antigravity::upsert_mcp_manual_recovery_conn(&conn, &rec1_updated)
            .unwrap();
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(
                &home,
                &conn,
                Some(&rev_b.sha256),
                Some(std::slice::from_ref(&key1)),
            )
            .is_err(),
            "同键更新 revision_tag/created_at 后，传入未携带新版本标记的旧键集合必须拒绝"
        );
        assert_eq!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .len(),
            1
        );

        let key2 = crate::database::dao::antigravity::make_mcp_manual_recovery_key(
            &cfg.to_string_lossy(),
            "/tmp/preserved_b.json",
            "second_swap_failed",
        );
        let rec2 = crate::database::dao::antigravity::McpManualRecoveryRecord {
            recovery_key: key2.clone(),
            target: cfg.to_string_lossy().to_string(),
            preserved: "/tmp/preserved_b.json".to_string(),
            reason: "second_swap_failed".to_string(),
            revision_tag: Some("tag-3".to_string()),
            created_at: "2026-12-18T03:00:00Z".to_string(),
        };
        crate::database::dao::antigravity::upsert_mcp_manual_recovery_conn(&conn, &rec2).unwrap();
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(
                &home,
                &conn,
                Some(&rev_b.sha256),
                Some(std::slice::from_ref(&key1)),
            )
            .is_err(),
            "存在新增冲突记录时传入旧键集合必须拒绝"
        );
        assert_eq!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .len(),
            2
        );

        // 场景 e (1)：正式文件不存在时按现有缺失契约返回明确缺失，不删锁
        std::fs::remove_file(&cfg).unwrap();
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(
                &home,
                &conn,
                Some(&rev_b.sha256),
                Some(&[key1.clone(), key2.clone()]),
            )
            .is_err(),
            "正式文件不存在时必须返回错误且不删锁"
        );
        assert_eq!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .len(),
            2
        );
        std::fs::write(&cfg, r#"{"mcpServers":{"srvB":{"command":"node"}}}"#).unwrap();

        // 场景 e (2)：多条记录中只核对部分时拒绝且不部分删除
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(
                &home,
                &conn,
                Some(&rev_b.sha256),
                Some(std::slice::from_ref(&key2)),
            )
            .is_err(),
            "只核对部分记录时必须拒绝且不部分删除"
        );
        assert_eq!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .len(),
            2
        );

        // 场景 d：查询预设基底失败 → 绝不能在查基底前提前清锁
        conn.execute_batch(
            "DROP TABLE antigravity_base_mcp;
             CREATE TABLE antigravity_base_mcp (broken INTEGER);",
        )
        .unwrap();
        assert!(
            confirm_antigravity_mcp_manual_recovery_with(
                &home,
                &conn,
                Some(&rev_b.sha256),
                Some(&[key1.clone(), key2.clone()]),
            )
            .is_err(),
            "查询预设基底失败时必须返回错误"
        );
        assert_eq!(
            crate::database::dao::antigravity::list_mcp_manual_recoveries_conn(&conn)
                .unwrap()
                .len(),
            2,
            "查询预设基底失败时绝不能在查基底前提前清锁"
        );
    }

    #[test]
    fn agy_r7_k09_cleanup_warnings_persist_across_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("tuvis.db");
        let warning = crate::services::resource::antigravity::deploy::CleanupWarning {
            extension_id: "skill-k09".into(),
            operation: "undeploy".into(),
            residue_path: "/tmp/tuvis 测试/残余 目录".into(),
            reason: "external_modified".into(),
            business_committed: true,
        };
        {
            let conn1 = rusqlite::Connection::open(&db_path).unwrap();
            crate::database::dao::antigravity::record_cleanup_warnings_conn(
                &conn1,
                std::slice::from_ref(&warning),
            )
            .unwrap();
        }
        // 模拟应用完整重启后重新打开 SQLite 读取结构化清理告警
        let conn2 = rusqlite::Connection::open(&db_path).unwrap();
        let loaded = crate::database::dao::antigravity::list_cleanup_warnings_conn(&conn2).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0], warning);

        crate::database::dao::antigravity::dismiss_cleanup_warnings_conn(&conn2, None).unwrap();
        assert!(
            crate::database::dao::antigravity::list_cleanup_warnings_conn(&conn2)
                .unwrap()
                .is_empty()
        );
    }
}

#[tauri::command]
pub fn preview_antigravity_restore(
) -> Result<crate::services::resource::antigravity::preset::RestorePreview, String> {
    crate::services::resource::antigravity::preset::preview_antigravity_restore()
}

use crate::services::antigravity_control::config::{self as shared, SharedView};

#[tauri::command]
pub async fn read_agy_shared() -> Result<SharedView, String> {
    tauri::async_runtime::spawn_blocking(|| shared::access(None))
        .await
        .map_err(|_| "unavailable".to_owned())?
        .map_err(str::to_owned)
}

#[tauri::command]
pub async fn change_agy_shared(expected: String, mode: String) -> Result<SharedView, String> {
    let cli = match mode.as_str() {
        "restore" => None,
        "off" | "attach" | "auto-start" => Some(
            crate::services::antigravity_quota::trusted_shared_program()
                .await
                .map_err(str::to_owned)?,
        ),
        _ => return Err("invalid".into()),
    };
    tauri::async_runtime::spawn_blocking(move || {
        shared::access(Some((&expected, &mode, cli.as_ref())))
    })
    .await
    .map_err(|_| "unavailable".to_owned())?
    .map_err(str::to_owned)
}

#[tauri::command]
pub async fn list_agy_cli_windows(
) -> Result<Vec<crate::services::antigravity_remote::CliWindow>, String> {
    tauri::async_runtime::spawn_blocking(crate::services::antigravity_remote::cli_windows)
        .await
        .map_err(|_| "unavailable".to_owned())
}

#[tauri::command]
pub async fn check_agy_cli_connection(session_id: String) -> &'static str {
    crate::services::antigravity_remote::check_cli(session_id)
        .await
        .unwrap_or("unverified")
}

#[tauri::command]
pub async fn diagnose_agy_cli_connection(
    session_id: String,
) -> crate::services::antigravity_remote::CliDiagnostic {
    crate::services::antigravity_remote::diagnose_cli(session_id).await
}

#[tauri::command]
pub async fn change_agy_cli_target(session_id: String, url: Option<String>) -> Result<(), String> {
    crate::services::antigravity_remote::change_cli(session_id, url).await
}
