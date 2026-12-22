// Skill 管理命令

/// 手动安装返回（Task 17）：success + frontmatter 专属预填建议。
/// `Result<(), String>` 改为结构体是破坏性 TS 变更，调用方（src/lib/api/skill.ts）
/// 已同步类型；目前前端消费方均忽略返回值，形状仅保证类型检查通过
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOutcome {
    pub success: bool,
    pub suggestion: Option<crate::services::resource::frontmatter::FrontmatterSuggestion>,
    /// 仓库更新触发的 Antigravity 受管副本同步结果（结构化，不只日志）。
    pub antigravity_sync: crate::services::resource::antigravity::actions::SyncReport,
}

#[tauri::command]
pub fn list_repo_skills() -> Vec<String> {
    crate::linker::list_repo_skills()
}

#[tauri::command]
pub fn install_skill(
    source_path: String,
    name: String,
    overwrite: Option<bool>,
) -> Result<ImportOutcome, String> {
    let antigravity_sync =
        crate::services::install_skill(&source_path, &name, overwrite.unwrap_or(false))?;
    // 建议计算失败（SKILL.md 读不到等）不阻断安装结果 → None（spec §6：只建议不强制；
    // 2026-09-15 裁决：手动导入弹提示当场确认，由前端呈现 Dialog）
    let suggestion = crate::services::resource::frontmatter::suggest_for_skill(&name);
    Ok(ImportOutcome {
        success: true,
        suggestion,
        antigravity_sync,
    })
}

#[tauri::command]
pub fn rescan_skills() -> Result<crate::services::ImportStats, String> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut skill_sources: Vec<crate::services::resource::SkillScanSource> =
        crate::adapter::TOOL_IDS
            .iter()
            .copied()
            .filter_map(|tool_id| {
                crate::adapter::primary_skill_dir(tool_id).map(|dir| {
                    crate::services::resource::SkillScanSource::Tool {
                        id: tool_id.to_string(),
                        dir,
                    }
                })
            })
            .collect();
    skill_sources.push(crate::services::resource::SkillScanSource::Shared {
        dir: home.join(".agents").join("skills"),
    });
    let plugin_sources: Vec<(String, std::path::PathBuf)> = crate::adapter::all_adapters_with_ids()
        .into_iter()
        .filter_map(|(tool_id, adapter)| {
            adapter
                .plugin_dirs()
                .into_iter()
                .next()
                .map(|dir| (tool_id.to_string(), dir))
        })
        .collect();
    rescan_skills_with(
        &home,
        &crate::database::connection::DB,
        &skill_sources,
        &plugin_sources,
        true,
    )
}

pub(crate) fn rescan_skills_with(
    home: &std::path::Path,
    db: &std::sync::Mutex<rusqlite::Connection>,
    skill_sources: &[crate::services::resource::SkillScanSource],
    plugin_sources: &[(String, std::path::PathBuf)],
    run_global_sync: bool,
) -> Result<crate::services::ImportStats, String> {
    let _guard = crate::services::resource::antigravity::actions::lock_skill_mutations();
    {
        let conn = db
            .lock()
            .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
        if crate::services::resource::antigravity::preset::has_unfinished_preset_step(&conn)? {
            return Err(
                "ANTIGRAVITY_PRESET_RECOVERY_PENDING: unfinished preset rollback requires recovery first; zero writes"
                    .into(),
            );
        }
        if crate::database::dao::antigravity::get_toggle_job_conn(&conn)
            .map_err(|e| e.to_string())?
            .is_some()
        {
            return Err(
                "ANTIGRAVITY_TOOL_TOGGLE_PENDING: unfinished tool toggle requires recovery first; zero writes"
                    .into(),
            );
        }
        crate::services::skill::repo_tx::recover_repo_ops(&conn)?;
    }
    let mut stats = crate::services::resource::auto_import_extensions_with_ctx_locked(
        home,
        db,
        skill_sources,
        plugin_sources,
        true,
        &_guard,
    );
    if run_global_sync {
        // rescan 同步触发补链与断链修复（spec 015 故事 6 场景 1）
        crate::services::sync_imported_skill_links();
    }
    // 强制重扫若更新了仓库内容，必须触发 Antigravity 已分配副本同步并返回结构化报告。
    let conn = db
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    let report =
        crate::services::resource::antigravity::actions::check_assigned_deployments(home, &conn);
    stats.antigravity_sync = Some(report);
    Ok(stats)
}

#[tauri::command]
pub fn assign_skill_to_subagent(
    skill_name: String,
    tool_id: String,
    sub_agent_id: String,
) -> Result<(), String> {
    if tool_id == "antigravity" {
        return Err(
            "ANTIGRAVITY_DEDICATED_IPC: use the dedicated Antigravity resource API".to_string(),
        );
    }
    // W5：未勾选工具的分配操作直接拒绝（数据保留在 DB）
    crate::services::tool_settings::ensure_tool_enabled(&tool_id)?;
    crate::services::assign_skill_to_subagent(&skill_name, &tool_id, &sub_agent_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;

    fn test_db() -> Mutex<rusqlite::Connection> {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::antigravity::ensure_tables_conn(&conn).unwrap();
        Mutex::new(conn)
    }

    #[test]
    fn agy_r5_i01_rescan_skills_import_and_link_does_not_deadlock() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let tool_skills = home.join(".claude").join("skills").join("alpha");
        std::fs::create_dir_all(&tool_skills).unwrap();
        std::fs::write(tool_skills.join("SKILL.md"), "---\nname: alpha\n---\n").unwrap();

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let db = test_db();
            let sources = vec![crate::services::resource::SkillScanSource::Tool {
                id: "claude".into(),
                dir: home.join(".claude").join("skills"),
            }];
            let res = rescan_skills_with(&home, &db, &sources, &[], false);
            let _ = tx.send(res);
        });

        let outcome = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("rescan_skills_with deadlocked on lock_skill_mutations()");
        let stats = outcome.expect("rescan_skills_with should succeed");
        assert_eq!(stats.imported, 1);
    }

    #[test]
    fn agy_r5_i01_rescan_skills_empty_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let db = test_db();
            let sources = vec![crate::services::resource::SkillScanSource::Tool {
                id: "claude".into(),
                dir: home.join(".claude").join("skills"),
            }];
            let _ = tx.send(rescan_skills_with(&home, &db, &sources, &[], false));
        });
        let stats = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("empty rescan timeout")
            .unwrap();
        assert_eq!(stats.imported, 0);
        assert_eq!(stats.newly_added, 0);
    }

    #[test]
    fn agy_r5_i01_rescan_skills_multiple_skills_consecutive() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        for name in ["s1", "s2", "s3"] {
            let dir = home.join(".claude").join("skills").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
        }
        let db = test_db();
        let sources = vec![crate::services::resource::SkillScanSource::Tool {
            id: "claude".into(),
            dir: home.join(".claude").join("skills"),
        }];
        let s1 = rescan_skills_with(&home, &db, &sources, &[], false).unwrap();
        assert_eq!(s1.imported, 3);
        assert_eq!(s1.newly_added, 3);
        let s2 = rescan_skills_with(&home, &db, &sources, &[], false).unwrap();
        assert_eq!(s2.imported, 3);
        assert_eq!(s2.newly_added, 0);
    }

    #[test]
    fn agy_r5_i01_rescan_and_install_concurrent() {
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let s_rescan = home.join(".claude").join("skills").join("alpha");
        std::fs::create_dir_all(&s_rescan).unwrap();
        std::fs::write(s_rescan.join("SKILL.md"), "---\nname: alpha\n---\n").unwrap();

        let s_install = tmp.path().join("install_src");
        std::fs::create_dir_all(&s_install).unwrap();
        std::fs::write(s_install.join("SKILL.md"), "---\nname: beta\n---\n").unwrap();

        let db = Arc::new(test_db());
        let (tx, rx) = mpsc::channel();

        let h1 = home.clone();
        let db1 = Arc::clone(&db);
        let tx1 = tx.clone();
        std::thread::spawn(move || {
            let sources = vec![crate::services::resource::SkillScanSource::Tool {
                id: "claude".into(),
                dir: h1.join(".claude").join("skills"),
            }];
            let _ = tx1.send((
                "rescan",
                rescan_skills_with(&h1, &db1, &sources, &[], false).map(|_| ()),
            ));
        });

        let h2 = home.clone();
        let db2 = Arc::clone(&db);
        std::thread::spawn(move || {
            let _g = crate::services::resource::antigravity::actions::lock_skill_mutations();
            let conn = db2.lock().unwrap();
            let ext = crate::database::ExtensionRecord {
                id: "skill-beta".into(),
                kind: "skill".into(),
                name: "beta".into(),
                description: None,
                source_path: s_install.to_string_lossy().into(),
                source_url: None,
                version: None,
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            };
            let r = crate::services::skill::repo_tx::install_skill_package(
                &h2,
                &conn,
                crate::services::skill::repo_tx::RepoSkillInstallArgs {
                    source_dir: &s_install,
                    rel_name: "beta",
                    overwrite: false,
                    manifest: None,
                    ext,
                    sync_if_changed: false,
                },
            )
            .map(|_| ());
            let _ = tx.send(("install", r));
        });

        for _ in 0..2 {
            let (tag, res) = rx
                .recv_timeout(Duration::from_secs(3))
                .expect("concurrent rescan+install deadlock");
            res.unwrap_or_else(|e| panic!("{tag} failed: {e}"));
        }
        assert!(home.join(".tuvis/skills/alpha/SKILL.md").is_file());
        assert!(home.join(".tuvis/skills/beta/SKILL.md").is_file());
    }

    #[test]
    fn agy_r5_i01_rescan_and_tool_toggle_concurrent() {
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let s_rescan = home.join(".claude").join("skills").join("alpha");
        std::fs::create_dir_all(&s_rescan).unwrap();
        std::fs::write(s_rescan.join("SKILL.md"), "---\nname: alpha\n---\n").unwrap();

        let db = Arc::new(test_db());
        let (tx, rx) = mpsc::channel();

        let h1 = home.clone();
        let db1 = Arc::clone(&db);
        let tx1 = tx.clone();
        std::thread::spawn(move || {
            let sources = vec![crate::services::resource::SkillScanSource::Tool {
                id: "claude".into(),
                dir: h1.join(".claude").join("skills"),
            }];
            let _ = tx1.send((
                "rescan",
                rescan_skills_with(&h1, &db1, &sources, &[], false).map(|_| ()),
            ));
        });

        let h2 = home.clone();
        let db2 = Arc::clone(&db);
        std::thread::spawn(move || {
            let _g = crate::services::resource::antigravity::actions::lock_skill_mutations();
            let conn = db2.lock().unwrap();
            let errs = crate::services::resource::antigravity::actions::disable_all_deployments(
                &h2, &conn,
            );
            let _ = tx.send((
                "toggle",
                if errs.is_empty() {
                    Ok(())
                } else {
                    Err(errs.join("; "))
                },
            ));
        });

        for _ in 0..2 {
            let (tag, res) = rx
                .recv_timeout(Duration::from_secs(3))
                .expect("concurrent rescan+toggle deadlock");
            res.unwrap_or_else(|e| panic!("{tag} failed: {e}"));
        }
    }
}
