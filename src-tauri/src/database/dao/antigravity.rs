//! Antigravity 部署归属、恢复日志与预设作用域 DAO（R07）。
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeploymentRecord {
    pub extension_id: String,
    pub scope: String,
    pub target_key: String,
    pub source_digest: String,
    pub deployed_digest: String,
    pub revision: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationRecord {
    pub op_id: String,
    pub extension_id: String,
    pub phase: String,
    pub recovery_json: String,
}

pub fn antigravity_project_id(path: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(path.as_bytes());
    let d = h.finalize();
    let mut out = String::from("agproj_");
    for b in &d[..8] {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn ensure_tables_conn(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS antigravity_deployments (
            extension_id TEXT PRIMARY KEY,
            scope TEXT NOT NULL CHECK(scope IN ('shared','cliOnly')),
            target_key TEXT NOT NULL UNIQUE,
            source_digest TEXT NOT NULL,
            deployed_digest TEXT NOT NULL,
            revision INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_operations (
            op_id TEXT PRIMARY KEY,
            extension_id TEXT NOT NULL UNIQUE,
            phase TEXT NOT NULL,
            recovery_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_preset_scopes (
            preset_id TEXT NOT NULL,
            extension_id TEXT NOT NULL,
            scope TEXT NOT NULL CHECK(scope IN ('shared','cliOnly')),
            PRIMARY KEY (preset_id, extension_id)
        );
        CREATE TABLE IF NOT EXISTS antigravity_disabled_deployments (
            extension_id TEXT PRIMARY KEY,
            scope TEXT NOT NULL CHECK(scope IN ('shared','cliOnly')),
            target_key TEXT NOT NULL,
            source_digest TEXT NOT NULL,
            deployed_digest TEXT NOT NULL,
            revision INTEGER NOT NULL,
            assignment_enabled INTEGER NOT NULL DEFAULT 1,
            assignment_link_status TEXT NOT NULL DEFAULT 'managed',
            backup_path TEXT,
            target_missing_before INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS antigravity_base_deployments (
            extension_id TEXT PRIMARY KEY,
            scope TEXT NOT NULL CHECK(scope IN ('shared','cliOnly')),
            target_key TEXT NOT NULL,
            source_digest TEXT NOT NULL,
            deployed_digest TEXT NOT NULL,
            revision INTEGER NOT NULL,
            backup_path TEXT
        );
        CREATE TABLE IF NOT EXISTS antigravity_preset_progress (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            preset_id TEXT NOT NULL,
            tool_id TEXT NOT NULL,
            step_order INTEGER NOT NULL,
            action TEXT NOT NULL,
            extension_id TEXT NOT NULL,
            phase TEXT NOT NULL,
            detail_json TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_base_mcp (
            tool_id TEXT PRIMARY KEY,
            backup_path TEXT,
            original_sha TEXT NOT NULL,
            applied_sha TEXT NOT NULL,
            original_existed INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_preset_mcp_ownership (
            tool_id TEXT PRIMARY KEY,
            names_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_operation_identities (
            extension_id TEXT PRIMARY KEY,
            staging_identity TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_extension_generations (
            extension_id TEXT PRIMARY KEY,
            generation INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS antigravity_projects (
            id TEXT PRIMARY KEY,
            path TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            selected_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_toggle_jobs (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            target_enabled INTEGER NOT NULL,
            phase TEXT NOT NULL,
            started_at TEXT NOT NULL,
            safety_dir TEXT,
            safety_conflict INTEGER NOT NULL DEFAULT 0,
            safety_conflict_ext TEXT,
            repair_json TEXT
        );
        CREATE TABLE IF NOT EXISTS antigravity_enable_actions (
            extension_id TEXT PRIMARY KEY,
            scope TEXT NOT NULL,
            target_key TEXT NOT NULL,
            deployed_digest TEXT NOT NULL,
            revision INTEGER NOT NULL,
            target_identity TEXT NOT NULL,
            phase TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_residue_quarantine (
            extension_id TEXT NOT NULL,
            source_path TEXT NOT NULL,
            quarantine_path TEXT NOT NULL,
            expected_digest TEXT NOT NULL,
            expected_identity TEXT NOT NULL,
            PRIMARY KEY (extension_id, source_path)
        );
        CREATE TABLE IF NOT EXISTS skill_repo_operations (
            op_id TEXT PRIMARY KEY,
            dest_path TEXT NOT NULL UNIQUE,
            staging_path TEXT NOT NULL,
            backup_path TEXT,
            old_digest TEXT,
            old_identity TEXT,
            new_digest TEXT NOT NULL,
            new_identity TEXT NOT NULL,
            phase TEXT NOT NULL,
            home_path TEXT NOT NULL DEFAULT '',
            ext_id TEXT,
            store_entry_id TEXT,
            store_prev_existed INTEGER NOT NULL DEFAULT 0,
            store_prev_entry_json TEXT,
            store_new_entry_json TEXT,
            tool_recovery_json TEXT,
            committed INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS antigravity_deployment_identities (
            extension_id TEXT PRIMARY KEY,
            target_identity TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_mcp_manual_recoveries (
            recovery_key TEXT PRIMARY KEY,
            target TEXT NOT NULL,
            preserved TEXT NOT NULL,
            reason TEXT NOT NULL,
            revision_tag TEXT,
            created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS antigravity_cleanup_warnings (
            warning_key TEXT PRIMARY KEY,
            resource_id TEXT NOT NULL,
            action TEXT NOT NULL,
            residual_path TEXT NOT NULL,
            reason TEXT NOT NULL,
            business_committed INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL
        );",
    )?;
    let has_safety = {
        let mut stmt = conn.prepare("PRAGMA table_info(antigravity_toggle_jobs)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        let mut found = false;
        for name in rows {
            if name? == "safety_dir" {
                found = true;
            }
        }
        found
    };
    if !has_safety {
        conn.execute(
            "ALTER TABLE antigravity_toggle_jobs ADD COLUMN safety_dir TEXT",
            [],
        )?;
    }
    for (col, ddl) in [
        ("home_path", "TEXT NOT NULL DEFAULT ''"),
        ("ext_id", "TEXT"),
        ("store_entry_id", "TEXT"),
        ("store_prev_existed", "INTEGER NOT NULL DEFAULT 0"),
        ("store_prev_entry_json", "TEXT"),
        ("store_new_entry_json", "TEXT"),
        ("tool_recovery_json", "TEXT"),
        ("committed", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        let has_col = {
            let mut stmt = conn.prepare("PRAGMA table_info(skill_repo_operations)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            let mut found = false;
            for name in rows {
                if name? == col {
                    found = true;
                }
            }
            found
        };
        if !has_col {
            conn.execute(
                &format!("ALTER TABLE skill_repo_operations ADD COLUMN {col} {ddl}"),
                [],
            )?;
        }
    }
    let has_missing_before = {
        let mut stmt = conn.prepare("PRAGMA table_info(antigravity_disabled_deployments)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        let mut found = false;
        for name in rows {
            if name? == "target_missing_before" {
                found = true;
            }
        }
        found
    };
    let has_safety_conflict = {
        let mut stmt = conn.prepare("PRAGMA table_info(antigravity_toggle_jobs)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        let mut found = false;
        for name in rows {
            if name? == "safety_conflict" {
                found = true;
            }
        }
        found
    };
    if !has_safety_conflict {
        conn.execute(
            "ALTER TABLE antigravity_toggle_jobs ADD COLUMN safety_conflict INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let has_conflict_ext = {
        let mut stmt = conn.prepare("PRAGMA table_info(antigravity_toggle_jobs)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        let mut found = false;
        for name in rows {
            if name? == "safety_conflict_ext" {
                found = true;
            }
        }
        found
    };
    if !has_conflict_ext {
        conn.execute(
            "ALTER TABLE antigravity_toggle_jobs ADD COLUMN safety_conflict_ext TEXT",
            [],
        )?;
    }
    let has_repair_json = {
        let mut stmt = conn.prepare("PRAGMA table_info(antigravity_toggle_jobs)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        let mut found = false;
        for name in rows {
            if name? == "repair_json" {
                found = true;
            }
        }
        found
    };
    if !has_repair_json {
        conn.execute(
            "ALTER TABLE antigravity_toggle_jobs ADD COLUMN repair_json TEXT",
            [],
        )?;
    }
    if !has_missing_before {
        conn.execute(
            "ALTER TABLE antigravity_disabled_deployments ADD COLUMN target_missing_before INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

fn map_deployment(row: &rusqlite::Row) -> rusqlite::Result<DeploymentRecord> {
    Ok(DeploymentRecord {
        extension_id: row.get(0)?,
        scope: row.get(1)?,
        target_key: row.get(2)?,
        source_digest: row.get(3)?,
        deployed_digest: row.get(4)?,
        revision: row.get(5)?,
    })
}

pub fn get_deployment_conn(
    conn: &Connection,
    extension_id: &str,
) -> rusqlite::Result<Option<DeploymentRecord>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT extension_id, scope, target_key, source_digest, deployed_digest, revision
         FROM antigravity_deployments WHERE extension_id = ?1",
        [extension_id],
        map_deployment,
    )
    .optional()
}

pub fn get_deployment_by_target_conn(
    conn: &Connection,
    target_key: &str,
) -> rusqlite::Result<Option<DeploymentRecord>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT extension_id, scope, target_key, source_digest, deployed_digest, revision
         FROM antigravity_deployments WHERE target_key = ?1",
        [target_key],
        map_deployment,
    )
    .optional()
}

pub fn list_deployments_conn(conn: &Connection) -> rusqlite::Result<Vec<DeploymentRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT extension_id, scope, target_key, source_digest, deployed_digest, revision
         FROM antigravity_deployments ORDER BY extension_id",
    )?;
    let rows = stmt.query_map([], map_deployment)?;
    rows.collect()
}

pub fn upsert_deployment_tx(tx: &Connection, rec: &DeploymentRecord) -> rusqlite::Result<()> {
    ensure_tables_conn(tx)?;
    tx.execute(
        "INSERT INTO antigravity_deployments
         (extension_id, scope, target_key, source_digest, deployed_digest, revision)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(extension_id) DO UPDATE SET
             scope=excluded.scope, target_key=excluded.target_key,
             source_digest=excluded.source_digest,
             deployed_digest=excluded.deployed_digest, revision=excluded.revision",
        params![
            rec.extension_id,
            rec.scope,
            rec.target_key,
            rec.source_digest,
            rec.deployed_digest,
            rec.revision
        ],
    )?;
    Ok(())
}

pub fn delete_deployment_tx(tx: &Connection, extension_id: &str) -> rusqlite::Result<()> {
    ensure_tables_conn(tx)?;
    tx.execute(
        "DELETE FROM antigravity_deployments WHERE extension_id = ?1",
        [extension_id],
    )?;
    // 每次移除部署记录都推进代际，旧页面令牌不能作用于后续重建的部署。
    tx.execute(
        "INSERT INTO antigravity_extension_generations (extension_id, generation)
         VALUES (?1, 1)
         ON CONFLICT(extension_id) DO UPDATE SET generation = generation + 1",
        [extension_id],
    )?;
    tx.execute(
        "DELETE FROM antigravity_operation_identities WHERE extension_id = ?1",
        [extension_id],
    )?;
    tx.execute(
        "DELETE FROM antigravity_deployment_identities WHERE extension_id = ?1",
        [extension_id],
    )?;
    Ok(())
}

pub fn set_deployment_identity_tx(
    tx: &Connection,
    extension_id: &str,
    identity: &str,
) -> rusqlite::Result<()> {
    ensure_tables_conn(tx)?;
    tx.execute(
        "INSERT INTO antigravity_deployment_identities (extension_id, target_identity)
         VALUES (?1, ?2)
         ON CONFLICT(extension_id) DO UPDATE SET target_identity = excluded.target_identity",
        params![extension_id, identity],
    )?;
    Ok(())
}

pub fn get_deployment_identity_conn(
    conn: &Connection,
    extension_id: &str,
) -> rusqlite::Result<Option<String>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT target_identity FROM antigravity_deployment_identities WHERE extension_id = ?1",
        [extension_id],
        |row| row.get(0),
    )
    .optional()
}

pub fn set_operation_identity_conn(
    conn: &Connection,
    extension_id: &str,
    identity: &str,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT INTO antigravity_operation_identities (extension_id, staging_identity)
         VALUES (?1, ?2)
         ON CONFLICT(extension_id) DO UPDATE SET staging_identity = excluded.staging_identity",
        params![extension_id, identity],
    )?;
    Ok(())
}

pub fn get_operation_identity_conn(
    conn: &Connection,
    extension_id: &str,
) -> rusqlite::Result<Option<String>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT staging_identity FROM antigravity_operation_identities WHERE extension_id = ?1",
        [extension_id],
        |row| row.get(0),
    )
    .optional()
}

pub fn delete_operation_identity_conn(
    conn: &Connection,
    extension_id: &str,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM antigravity_operation_identities WHERE extension_id = ?1",
        [extension_id],
    )?;
    Ok(())
}

pub fn get_generation_conn(conn: &Connection, extension_id: &str) -> rusqlite::Result<i64> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT generation FROM antigravity_extension_generations WHERE extension_id = ?1",
        [extension_id],
        |row| row.get(0),
    )
    .optional()
    .map(|v| v.unwrap_or(0))
}

pub fn get_operation_conn(
    conn: &Connection,
    extension_id: &str,
) -> rusqlite::Result<Option<OperationRecord>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT op_id, extension_id, phase, recovery_json FROM antigravity_operations
         WHERE extension_id = ?1",
        [extension_id],
        |row| {
            Ok(OperationRecord {
                op_id: row.get(0)?,
                extension_id: row.get(1)?,
                phase: row.get(2)?,
                recovery_json: row.get(3)?,
            })
        },
    )
    .optional()
}

pub fn list_operations_conn(conn: &Connection) -> rusqlite::Result<Vec<OperationRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT op_id, extension_id, phase, recovery_json FROM antigravity_operations
         ORDER BY op_id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(OperationRecord {
            op_id: row.get(0)?,
            extension_id: row.get(1)?,
            phase: row.get(2)?,
            recovery_json: row.get(3)?,
        })
    })?;
    rows.collect()
}

pub fn upsert_operation_tx(tx: &Connection, rec: &OperationRecord) -> rusqlite::Result<()> {
    ensure_tables_conn(tx)?;
    tx.execute(
        "INSERT INTO antigravity_operations (op_id, extension_id, phase, recovery_json)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(extension_id) DO UPDATE SET
             op_id=excluded.op_id, phase=excluded.phase,
             recovery_json=excluded.recovery_json",
        params![rec.op_id, rec.extension_id, rec.phase, rec.recovery_json],
    )?;
    Ok(())
}

pub fn delete_operation_tx(tx: &Connection, extension_id: &str) -> rusqlite::Result<()> {
    ensure_tables_conn(tx)?;
    tx.execute(
        "DELETE FROM antigravity_operations WHERE extension_id = ?1",
        [extension_id],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidueQuarantineRecord {
    pub extension_id: String,
    pub source_path: String,
    pub quarantine_path: String,
    pub expected_digest: String,
    pub expected_identity: String,
}

pub fn get_residue_quarantine_conn(
    conn: &Connection,
    extension_id: &str,
    source_path: &str,
) -> rusqlite::Result<Option<ResidueQuarantineRecord>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT extension_id, source_path, quarantine_path, expected_digest, expected_identity
         FROM antigravity_residue_quarantine
         WHERE extension_id = ?1 AND source_path = ?2",
        params![extension_id, source_path],
        |row| {
            Ok(ResidueQuarantineRecord {
                extension_id: row.get(0)?,
                source_path: row.get(1)?,
                quarantine_path: row.get(2)?,
                expected_digest: row.get(3)?,
                expected_identity: row.get(4)?,
            })
        },
    )
    .optional()
}

pub fn upsert_residue_quarantine_conn(
    conn: &Connection,
    rec: &ResidueQuarantineRecord,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT INTO antigravity_residue_quarantine
         (extension_id, source_path, quarantine_path, expected_digest, expected_identity)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(extension_id, source_path) DO UPDATE SET
             quarantine_path=excluded.quarantine_path,
             expected_digest=excluded.expected_digest,
             expected_identity=excluded.expected_identity",
        params![
            rec.extension_id,
            rec.source_path,
            rec.quarantine_path,
            rec.expected_digest,
            rec.expected_identity
        ],
    )?;
    Ok(())
}

pub fn delete_residue_quarantine_conn(
    conn: &Connection,
    extension_id: &str,
    source_path: &str,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM antigravity_residue_quarantine
         WHERE extension_id = ?1 AND source_path = ?2",
        params![extension_id, source_path],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpManualRecoveryRecord {
    #[serde(default)]
    pub recovery_key: String,
    pub target: String,
    pub preserved: String,
    pub reason: String,
    #[serde(default)]
    pub revision_tag: Option<String>,
    #[serde(default)]
    pub created_at: String,
}

pub fn make_mcp_manual_recovery_key(target: &str, preserved: &str, reason: &str) -> String {
    format!("{target}|{preserved}|{reason}")
}

pub fn list_mcp_manual_recoveries_conn(
    conn: &Connection,
) -> rusqlite::Result<Vec<McpManualRecoveryRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT recovery_key, target, preserved, reason, revision_tag, created_at
         FROM antigravity_mcp_manual_recoveries
         ORDER BY created_at ASC, recovery_key ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(McpManualRecoveryRecord {
            recovery_key: row.get(0)?,
            target: row.get(1)?,
            preserved: row.get(2)?,
            reason: row.get(3)?,
            revision_tag: row.get(4)?,
            created_at: row.get(5)?,
        })
    })?;
    rows.collect()
}

pub fn record_cleanup_warnings_conn(
    conn: &Connection,
    warnings: &[crate::services::resource::antigravity::deploy::CleanupWarning],
) -> rusqlite::Result<()> {
    if warnings.is_empty() {
        return Ok(());
    }
    ensure_tables_conn(conn)?;
    let now = chrono::Utc::now().to_rfc3339();
    for w in warnings {
        let key = format!(
            "{}|{}|{}|{}",
            w.extension_id, w.operation, w.residue_path, w.reason
        );
        conn.execute(
            "INSERT INTO antigravity_cleanup_warnings
             (warning_key, resource_id, action, residual_path, reason, business_committed, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(warning_key) DO UPDATE SET
               business_committed=excluded.business_committed,
               created_at=excluded.created_at",
            params![
                key,
                w.extension_id,
                w.operation,
                w.residue_path,
                w.reason,
                if w.business_committed { 1i64 } else { 0i64 },
                now,
            ],
        )?;
    }
    Ok(())
}

pub fn list_cleanup_warnings_conn(
    conn: &Connection,
) -> rusqlite::Result<Vec<crate::services::resource::antigravity::deploy::CleanupWarning>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT resource_id, action, residual_path, reason, business_committed
         FROM antigravity_cleanup_warnings
         ORDER BY created_at ASC, warning_key ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(
            crate::services::resource::antigravity::deploy::CleanupWarning {
                extension_id: row.get(0)?,
                operation: row.get(1)?,
                residue_path: row.get(2)?,
                reason: row.get(3)?,
                business_committed: row.get::<_, i64>(4)? != 0,
            },
        )
    })?;
    rows.collect()
}

pub fn dismiss_cleanup_warnings_conn(
    conn: &Connection,
    keys: Option<&[String]>,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    match keys {
        None => {
            conn.execute("DELETE FROM antigravity_cleanup_warnings", [])?;
        }
        Some(list) => {
            for k in list {
                conn.execute(
                    "DELETE FROM antigravity_cleanup_warnings WHERE warning_key = ?1",
                    [k.as_str()],
                )?;
            }
        }
    }
    Ok(())
}

pub fn upsert_mcp_manual_recovery_conn(
    conn: &Connection,
    rec: &McpManualRecoveryRecord,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT INTO antigravity_mcp_manual_recoveries
         (recovery_key, target, preserved, reason, revision_tag, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(recovery_key) DO UPDATE SET
             revision_tag=COALESCE(excluded.revision_tag, antigravity_mcp_manual_recoveries.revision_tag),
             created_at=excluded.created_at",
        params![
            rec.recovery_key,
            rec.target,
            rec.preserved,
            rec.reason,
            rec.revision_tag,
            rec.created_at,
        ],
    )?;
    Ok(())
}

pub fn clear_mcp_manual_recoveries_conn(conn: &Connection) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute("DELETE FROM antigravity_mcp_manual_recoveries", [])?;
    Ok(())
}

pub fn delete_mcp_manual_recovery_by_key_conn(
    conn: &Connection,
    recovery_key: &str,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM antigravity_mcp_manual_recoveries WHERE recovery_key = ?1",
        [recovery_key],
    )?;
    Ok(())
}

pub fn parse_manual_recovery_errors(raw: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let prefix = "ANTIGRAVITY_MCP_MANUAL_RECOVERY:";
    let mut rest = raw;
    while let Some(idx) = rest.find(prefix) {
        let after = &rest[idx + prefix.len()..];
        let segment_end = after.find(prefix).unwrap_or(after.len());
        let segment = &after[..segment_end];
        if let (Some(t_idx), Some(p_idx), Some(r_idx)) = (
            segment.find("target="),
            segment
                .find("| preserved=")
                .or_else(|| segment.find("|preserved=")),
            segment
                .find("| reason=")
                .or_else(|| segment.find("|reason=")),
        ) {
            let target = segment[t_idx + "target=".len()..p_idx].trim().to_string();
            let p_val_start = segment[p_idx..]
                .find('=')
                .map(|o| p_idx + o + 1)
                .unwrap_or(p_idx);
            let preserved = segment[p_val_start..r_idx].trim().to_string();
            let r_val_start = segment[r_idx..]
                .find('=')
                .map(|o| r_idx + o + 1)
                .unwrap_or(r_idx);
            let reason_raw = segment[r_val_start..].trim();
            let reason = reason_raw
                .split(|c: char| c.is_whitespace() || c == ';')
                .next()
                .unwrap_or(reason_raw)
                .to_string();
            if !target.is_empty() && !preserved.is_empty() && !reason.is_empty() {
                out.push((target, preserved, reason));
            }
        }
        rest = &after[segment_end..];
    }
    out
}

pub fn record_manual_recovery_from_error_conn(
    conn: &Connection,
    err_msg: &str,
    revision_tag: Option<&str>,
) -> rusqlite::Result<usize> {
    let items = parse_manual_recovery_errors(err_msg);
    let now = chrono::Utc::now().to_rfc3339();
    let mut count = 0;
    for (target, preserved, reason) in items {
        let key = make_mcp_manual_recovery_key(&target, &preserved, &reason);
        upsert_mcp_manual_recovery_conn(
            conn,
            &McpManualRecoveryRecord {
                recovery_key: key,
                target,
                preserved,
                reason,
                revision_tag: revision_tag.map(|s| s.to_string()),
                created_at: now.clone(),
            },
        )?;
        count += 1;
    }
    Ok(count)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRepoOpRecord {
    pub op_id: String,
    pub dest_path: String,
    pub staging_path: String,
    pub backup_path: Option<String>,
    pub old_digest: Option<String>,
    pub old_identity: Option<String>,
    pub new_digest: String,
    pub new_identity: String,
    pub phase: String,
    pub home_path: String,
    pub ext_id: Option<String>,
    pub store_entry_id: Option<String>,
    pub store_prev_existed: bool,
    pub store_prev_entry_json: Option<String>,
    pub store_new_entry_json: Option<String>,
    pub committed: bool,
}

pub fn upsert_skill_repo_op_conn(
    conn: &Connection,
    rec: &SkillRepoOpRecord,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT INTO skill_repo_operations
         (op_id, dest_path, staging_path, backup_path, old_digest, old_identity, new_digest, new_identity, phase,
          home_path, ext_id, store_entry_id, store_prev_existed, store_prev_entry_json, store_new_entry_json, committed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(dest_path) DO UPDATE SET
             op_id=excluded.op_id,
             staging_path=excluded.staging_path,
             backup_path=excluded.backup_path,
             old_digest=excluded.old_digest,
             old_identity=excluded.old_identity,
             new_digest=excluded.new_digest,
             new_identity=excluded.new_identity,
             phase=excluded.phase,
             home_path=excluded.home_path,
             ext_id=excluded.ext_id,
             store_entry_id=excluded.store_entry_id,
             store_prev_existed=excluded.store_prev_existed,
             store_prev_entry_json=excluded.store_prev_entry_json,
             store_new_entry_json=excluded.store_new_entry_json,
             tool_recovery_json=NULL,
             committed=excluded.committed",
        params![
            rec.op_id,
            rec.dest_path,
            rec.staging_path,
            rec.backup_path,
            rec.old_digest,
            rec.old_identity,
            rec.new_digest,
            rec.new_identity,
            rec.phase,
            rec.home_path,
            rec.ext_id,
            rec.store_entry_id,
            rec.store_prev_existed as i64,
            rec.store_prev_entry_json,
            rec.store_new_entry_json,
            rec.committed as i64,
        ],
    )?;
    Ok(())
}

pub fn advance_skill_repo_op_phase_conn(
    conn: &Connection,
    op_id: &str,
    expected_phase: &str,
    next_phase: &str,
) -> Result<(), String> {
    let changed = conn
        .execute(
            "UPDATE skill_repo_operations
             SET phase = ?1
             WHERE op_id = ?2 AND phase = ?3 AND committed = 0",
            params![next_phase, op_id, expected_phase],
        )
        .map_err(|e| {
            format!("ANTIGRAVITY_DATABASE_READ_FAIL: repo op phase advance failed: {e}")
        })?;
    if changed != 1 {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: repo op {op_id} missing or phase mismatch (expected {expected_phase}, affected {changed}); aborting"
        ));
    }
    Ok(())
}

pub fn mark_skill_repo_op_committed_conn(
    conn: &Connection,
    op_id: &str,
    expected_phase: &str,
) -> Result<(), String> {
    let changed = conn
        .execute(
            "UPDATE skill_repo_operations
             SET committed = 1, phase = 'committed'
             WHERE op_id = ?1 AND phase = ?2 AND committed = 0",
            params![op_id, expected_phase],
        )
        .map_err(|e| format!("ANTIGRAVITY_DATABASE_READ_FAIL: repo commit mark failed: {e}"))?;
    if changed != 1 {
        return Err(format!(
            "ANTIGRAVITY_DEPLOY_CONFLICT: repo op {op_id} missing or phase/committed mismatch at commit (expected {expected_phase}, affected {changed}); aborting"
        ));
    }
    Ok(())
}

pub fn list_skill_repo_ops_conn(conn: &Connection) -> rusqlite::Result<Vec<SkillRepoOpRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT op_id, dest_path, staging_path, backup_path, old_digest, old_identity, new_digest, new_identity, phase,
                home_path, ext_id, store_entry_id, store_prev_existed, store_prev_entry_json, store_new_entry_json, committed
         FROM skill_repo_operations",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SkillRepoOpRecord {
            op_id: row.get(0)?,
            dest_path: row.get(1)?,
            staging_path: row.get(2)?,
            backup_path: row.get(3)?,
            old_digest: row.get(4)?,
            old_identity: row.get(5)?,
            new_digest: row.get(6)?,
            new_identity: row.get(7)?,
            phase: row.get(8)?,
            home_path: row.get(9)?,
            ext_id: row.get(10)?,
            store_entry_id: row.get(11)?,
            store_prev_existed: row.get::<_, i64>(12)? != 0,
            store_prev_entry_json: row.get(13)?,
            store_new_entry_json: row.get(14)?,
            committed: row.get::<_, i64>(15)? != 0,
        })
    })?;
    rows.collect()
}

pub fn delete_skill_repo_op_conn(conn: &Connection, op_id: &str) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM skill_repo_operations WHERE op_id = ?1",
        [op_id],
    )?;
    Ok(())
}

pub fn set_skill_repo_op_tool_recovery_conn(
    conn: &Connection,
    op_id: &str,
    tool_recovery_json: Option<&str>,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "UPDATE skill_repo_operations SET tool_recovery_json = ?1 WHERE op_id = ?2",
        params![tool_recovery_json, op_id],
    )?;
    Ok(())
}

pub fn get_skill_repo_op_tool_recovery_conn(
    conn: &Connection,
    op_id: &str,
) -> rusqlite::Result<Option<String>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT tool_recovery_json FROM skill_repo_operations WHERE op_id = ?1",
        [op_id],
        |row| row.get(0),
    )
    .optional()
    .map(|opt| opt.flatten())
}

pub fn set_preset_scope_conn(
    conn: &Connection,
    preset_id: &str,
    extension_id: &str,
    scope: &str,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT INTO antigravity_preset_scopes (preset_id, extension_id, scope)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(preset_id, extension_id) DO UPDATE SET scope=excluded.scope",
        params![preset_id, extension_id, scope],
    )?;
    Ok(())
}

pub fn get_preset_scope_conn(
    conn: &Connection,
    preset_id: &str,
    extension_id: &str,
) -> rusqlite::Result<Option<String>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT scope FROM antigravity_preset_scopes WHERE preset_id = ?1 AND extension_id = ?2",
        params![preset_id, extension_id],
        |row| row.get(0),
    )
    .optional()
}

pub fn list_preset_scopes_conn(
    conn: &Connection,
    preset_id: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT extension_id, scope FROM antigravity_preset_scopes WHERE preset_id = ?1
         ORDER BY extension_id",
    )?;
    let rows = stmt.query_map([preset_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

pub fn delete_preset_scopes_conn(conn: &Connection, preset_id: &str) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM antigravity_preset_scopes WHERE preset_id = ?1",
        [preset_id],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisabledDeploymentRecord {
    pub extension_id: String,
    pub scope: String,
    pub target_key: String,
    pub source_digest: String,
    pub deployed_digest: String,
    pub revision: i64,
    pub assignment_enabled: bool,
    pub assignment_link_status: String,
    #[serde(default)]
    pub backup_path: Option<String>,
    #[serde(default)]
    pub target_missing_before: bool,
}

pub fn replace_disabled_deployments_tx(
    tx: &Connection,
    records: &[DisabledDeploymentRecord],
) -> rusqlite::Result<()> {
    ensure_tables_conn(tx)?;
    tx.execute("DELETE FROM antigravity_disabled_deployments", [])?;
    for r in records {
        tx.execute(
            "INSERT INTO antigravity_disabled_deployments
             (extension_id, scope, target_key, source_digest, deployed_digest, revision,
              assignment_enabled, assignment_link_status, backup_path, target_missing_before)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                r.extension_id,
                r.scope,
                r.target_key,
                r.source_digest,
                r.deployed_digest,
                r.revision,
                r.assignment_enabled as i64,
                r.assignment_link_status,
                r.backup_path,
                r.target_missing_before as i64
            ],
        )?;
    }
    Ok(())
}

pub fn list_disabled_deployments_conn(
    conn: &Connection,
) -> rusqlite::Result<Vec<DisabledDeploymentRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT extension_id, scope, target_key, source_digest, deployed_digest, revision,
                assignment_enabled, assignment_link_status, backup_path, target_missing_before
         FROM antigravity_disabled_deployments ORDER BY extension_id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(DisabledDeploymentRecord {
            extension_id: row.get(0)?,
            scope: row.get(1)?,
            target_key: row.get(2)?,
            source_digest: row.get(3)?,
            deployed_digest: row.get(4)?,
            revision: row.get(5)?,
            assignment_enabled: row.get::<_, i64>(6)? != 0,
            assignment_link_status: row.get(7)?,
            backup_path: row.get(8)?,
            target_missing_before: row.get::<_, i64>(9)? != 0,
        })
    })?;
    rows.collect()
}

pub fn delete_disabled_deployments_conn(conn: &Connection) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute("DELETE FROM antigravity_disabled_deployments", [])?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BaseDeploymentRecord {
    pub extension_id: String,
    pub scope: String,
    pub target_key: String,
    pub source_digest: String,
    pub deployed_digest: String,
    pub revision: i64,
    pub backup_path: Option<String>,
}

pub fn replace_base_deployments_tx(
    tx: &Connection,
    records: &[BaseDeploymentRecord],
) -> rusqlite::Result<()> {
    ensure_tables_conn(tx)?;
    tx.execute("DELETE FROM antigravity_base_deployments", [])?;
    for r in records {
        tx.execute(
            "INSERT INTO antigravity_base_deployments
             (extension_id, scope, target_key, source_digest, deployed_digest, revision, backup_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                r.extension_id,
                r.scope,
                r.target_key,
                r.source_digest,
                r.deployed_digest,
                r.revision,
                r.backup_path
            ],
        )?;
    }
    Ok(())
}

pub fn list_base_deployments_conn(
    conn: &Connection,
) -> rusqlite::Result<Vec<BaseDeploymentRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT extension_id, scope, target_key, source_digest, deployed_digest, revision, backup_path
         FROM antigravity_base_deployments ORDER BY extension_id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(BaseDeploymentRecord {
            extension_id: row.get(0)?,
            scope: row.get(1)?,
            target_key: row.get(2)?,
            source_digest: row.get(3)?,
            deployed_digest: row.get(4)?,
            revision: row.get(5)?,
            backup_path: row.get(6)?,
        })
    })?;
    rows.collect()
}

pub fn delete_base_deployments_tx(tx: &Connection) -> rusqlite::Result<()> {
    ensure_tables_conn(tx)?;
    tx.execute("DELETE FROM antigravity_base_deployments", [])?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PresetProgressRecord {
    pub id: i64,
    pub preset_id: String,
    pub tool_id: String,
    pub step_order: i64,
    pub action: String,
    pub extension_id: String,
    pub phase: String,
    pub detail_json: String,
}

pub fn delete_preset_progress_conn(
    conn: &Connection,
    preset_id: &str,
    tool_id: &str,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM antigravity_preset_progress WHERE preset_id = ?1 AND tool_id = ?2",
        params![preset_id, tool_id],
    )?;
    Ok(())
}

pub fn add_preset_progress_conn(
    conn: &Connection,
    preset_id: &str,
    tool_id: &str,
    step_order: i64,
    action: &str,
    extension_id: &str,
    phase: &str,
    detail_json: &str,
) -> rusqlite::Result<i64> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT INTO antigravity_preset_progress
         (preset_id, tool_id, step_order, action, extension_id, phase, detail_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            preset_id,
            tool_id,
            step_order,
            action,
            extension_id,
            phase,
            detail_json,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn set_preset_progress_phase_conn(
    conn: &Connection,
    id: i64,
    phase: &str,
    detail_json: Option<&str>,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    let updated = match detail_json {
        Some(detail) => conn.execute(
            "UPDATE antigravity_preset_progress SET phase = ?2, detail_json = ?3 WHERE id = ?1",
            params![id, phase, detail],
        )?,
        None => conn.execute(
            "UPDATE antigravity_preset_progress SET phase = ?2 WHERE id = ?1",
            params![id, phase],
        )?,
    };
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

pub fn update_preset_progress_detail_conn(
    conn: &Connection,
    id: i64,
    detail_json: &str,
) -> rusqlite::Result<usize> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "UPDATE antigravity_preset_progress SET detail_json = ?2 WHERE id = ?1",
        params![id, detail_json],
    )
}

pub fn list_all_preset_progress_conn(
    conn: &Connection,
    tool_id: &str,
) -> rusqlite::Result<Vec<PresetProgressRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT id, preset_id, tool_id, step_order, action, extension_id, phase, detail_json
         FROM antigravity_preset_progress WHERE tool_id = ?1 ORDER BY step_order, id",
    )?;
    let rows = stmt.query_map([tool_id], |row| {
        Ok(PresetProgressRecord {
            id: row.get(0)?,
            preset_id: row.get(1)?,
            tool_id: row.get(2)?,
            step_order: row.get(3)?,
            action: row.get(4)?,
            extension_id: row.get(5)?,
            phase: row.get(6)?,
            detail_json: row.get(7)?,
        })
    })?;
    rows.collect()
}

pub fn list_preset_progress_conn(
    conn: &Connection,
    preset_id: &str,
    tool_id: &str,
) -> rusqlite::Result<Vec<PresetProgressRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT id, preset_id, tool_id, step_order, action, extension_id, phase, detail_json
         FROM antigravity_preset_progress
         WHERE preset_id = ?1 AND tool_id = ?2 ORDER BY step_order, id",
    )?;
    let rows = stmt.query_map(params![preset_id, tool_id], |row| {
        Ok(PresetProgressRecord {
            id: row.get(0)?,
            preset_id: row.get(1)?,
            tool_id: row.get(2)?,
            step_order: row.get(3)?,
            action: row.get(4)?,
            extension_id: row.get(5)?,
            phase: row.get(6)?,
            detail_json: row.get(7)?,
        })
    })?;
    rows.collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BaseMcpRecord {
    pub tool_id: String,
    pub backup_path: Option<String>,
    pub original_sha: String,
    pub applied_sha: String,
    pub original_existed: bool,
}

pub fn save_base_mcp_conn(conn: &Connection, rec: &BaseMcpRecord) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT OR REPLACE INTO antigravity_base_mcp
         (tool_id, backup_path, original_sha, applied_sha, original_existed)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            rec.tool_id,
            rec.backup_path,
            rec.original_sha,
            rec.applied_sha,
            rec.original_existed as i64
        ],
    )?;
    Ok(())
}

pub fn get_base_mcp_conn(
    conn: &Connection,
    tool_id: &str,
) -> rusqlite::Result<Option<BaseMcpRecord>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT tool_id, backup_path, original_sha, applied_sha, original_existed
         FROM antigravity_base_mcp WHERE tool_id = ?1",
        [tool_id],
        |row| {
            Ok(BaseMcpRecord {
                tool_id: row.get(0)?,
                backup_path: row.get(1)?,
                original_sha: row.get(2)?,
                applied_sha: row.get(3)?,
                original_existed: row.get::<_, i64>(4)? != 0,
            })
        },
    )
    .optional()
}

pub fn update_base_mcp_applied_conn(
    conn: &Connection,
    tool_id: &str,
    applied_sha: &str,
) -> rusqlite::Result<usize> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "UPDATE antigravity_base_mcp SET applied_sha = ?2 WHERE tool_id = ?1",
        params![tool_id, applied_sha],
    )
}

pub fn delete_base_mcp_conn(conn: &Connection, tool_id: &str) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM antigravity_base_mcp WHERE tool_id = ?1",
        [tool_id],
    )?;
    Ok(())
}

pub fn get_preset_mcp_ownership_conn(
    conn: &Connection,
    tool_id: &str,
) -> rusqlite::Result<Vec<String>> {
    ensure_tables_conn(conn)?;
    let raw: Option<String> = conn
        .query_row(
            "SELECT names_json FROM antigravity_preset_mcp_ownership WHERE tool_id = ?1",
            [tool_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut names: Vec<String> = serde_json::from_str(&raw)
        .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
    names.sort();
    names.dedup();
    Ok(names)
}

pub fn set_preset_mcp_ownership_conn(
    conn: &Connection,
    tool_id: &str,
    names: &[String],
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    let mut sorted = names.to_vec();
    sorted.sort();
    sorted.dedup();
    let raw = serde_json::to_string(&sorted)
        .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
    conn.execute(
        "INSERT INTO antigravity_preset_mcp_ownership (tool_id, names_json)
         VALUES (?1, ?2)
         ON CONFLICT(tool_id) DO UPDATE SET names_json = excluded.names_json",
        params![tool_id, raw],
    )?;
    Ok(())
}

pub fn delete_preset_mcp_ownership_conn(conn: &Connection, tool_id: &str) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM antigravity_preset_mcp_ownership WHERE tool_id = ?1",
        [tool_id],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToggleJobRecord {
    pub target_enabled: bool,
    pub phase: String,
    pub started_at: String,
    pub safety_dir: Option<String>,
    pub safety_conflict: bool,
    pub safety_conflict_ext: Option<String>,
    pub repair_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnableActionRecord {
    pub extension_id: String,
    pub scope: String,
    pub target_key: String,
    pub deployed_digest: String,
    pub revision: i64,
    pub target_identity: String,
    pub phase: String,
}

pub fn upsert_enable_action_conn(
    conn: &Connection,
    rec: &EnableActionRecord,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT INTO antigravity_enable_actions
         (extension_id, scope, target_key, deployed_digest, revision, target_identity, phase)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(extension_id) DO UPDATE SET
             scope=excluded.scope, target_key=excluded.target_key,
             deployed_digest=excluded.deployed_digest, revision=excluded.revision,
             target_identity=excluded.target_identity, phase=excluded.phase",
        params![
            rec.extension_id,
            rec.scope,
            rec.target_key,
            rec.deployed_digest,
            rec.revision,
            rec.target_identity,
            rec.phase
        ],
    )?;
    Ok(())
}

pub fn get_enable_action_conn(
    conn: &Connection,
    extension_id: &str,
) -> rusqlite::Result<Option<EnableActionRecord>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT extension_id, scope, target_key, deployed_digest, revision, target_identity, phase
         FROM antigravity_enable_actions WHERE extension_id = ?1",
        [extension_id],
        |row| {
            Ok(EnableActionRecord {
                extension_id: row.get(0)?,
                scope: row.get(1)?,
                target_key: row.get(2)?,
                deployed_digest: row.get(3)?,
                revision: row.get(4)?,
                target_identity: row.get(5)?,
                phase: row.get(6)?,
            })
        },
    )
    .optional()
}

pub fn delete_enable_action_conn(conn: &Connection, extension_id: &str) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "DELETE FROM antigravity_enable_actions WHERE extension_id = ?1",
        [extension_id],
    )?;
    Ok(())
}

pub fn delete_enable_actions_conn(conn: &Connection) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute("DELETE FROM antigravity_enable_actions", [])?;
    Ok(())
}

pub fn get_toggle_job_conn(conn: &Connection) -> rusqlite::Result<Option<ToggleJobRecord>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT target_enabled, phase, started_at, safety_dir, safety_conflict, safety_conflict_ext, repair_json FROM antigravity_toggle_jobs WHERE id = 1",
        [],
        |row| {
            Ok(ToggleJobRecord {
                target_enabled: row.get::<_, i64>(0)? != 0,
                phase: row.get(1)?,
                started_at: row.get(2)?,
                safety_dir: row.get(3)?,
                safety_conflict: row.get::<_, i64>(4)? != 0,
                safety_conflict_ext: row.get(5)?,
                repair_json: row.get(6)?,
            })
        },
    )
    .optional()
}

pub fn save_toggle_job_conn(
    conn: &Connection,
    target_enabled: bool,
    phase: &str,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute(
        "INSERT INTO antigravity_toggle_jobs (id, target_enabled, phase, started_at)
         VALUES (1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET target_enabled = excluded.target_enabled, phase = excluded.phase",
        params![target_enabled as i64, phase, chrono::Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

pub fn set_toggle_job_safety_conn(
    conn: &Connection,
    safety_dir: Option<&str>,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    let updated = conn.execute(
        "UPDATE antigravity_toggle_jobs SET safety_dir = ?1 WHERE id = 1",
        params![safety_dir],
    )?;
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

pub fn set_toggle_job_safety_conflict_conn(
    conn: &Connection,
    conflict: bool,
    conflict_ext: Option<&str>,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    let updated = conn.execute(
        "UPDATE antigravity_toggle_jobs
         SET safety_conflict = ?1, safety_conflict_ext = ?2
         WHERE id = 1",
        params![conflict as i64, conflict_ext],
    )?;
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

pub fn set_toggle_job_repair_state_conn(
    conn: &Connection,
    repair_json: Option<&str>,
    conflict: bool,
    conflict_ext: Option<&str>,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    let updated = conn.execute(
        "UPDATE antigravity_toggle_jobs
         SET repair_json = ?1, safety_conflict = ?2, safety_conflict_ext = ?3
         WHERE id = 1",
        params![repair_json, conflict as i64, conflict_ext],
    )?;
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

pub fn set_toggle_job_repair_json_conn(
    conn: &Connection,
    repair_json: Option<&str>,
) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    let updated = conn.execute(
        "UPDATE antigravity_toggle_jobs SET repair_json = ?1 WHERE id = 1",
        params![repair_json],
    )?;
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

pub fn delete_toggle_job_conn(conn: &Connection) -> rusqlite::Result<()> {
    ensure_tables_conn(conn)?;
    conn.execute("DELETE FROM antigravity_toggle_jobs WHERE id = 1", [])?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: String,
    pub path: String,
    pub name: String,
    pub selected_at: String,
}

pub fn register_project_conn(
    conn: &Connection,
    path: &str,
    name: &str,
) -> rusqlite::Result<ProjectRecord> {
    ensure_tables_conn(conn)?;
    let existing: Option<ProjectRecord> = conn
        .query_row(
            "SELECT id, path, name, selected_at FROM antigravity_projects WHERE path = ?1",
            [path],
            |row| {
                Ok(ProjectRecord {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    name: row.get(2)?,
                    selected_at: row.get(3)?,
                })
            },
        )
        .optional()?;
    if let Some(rec) = existing {
        return Ok(rec);
    }
    let id = antigravity_project_id(path);
    let now = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO antigravity_projects (id, path, name, selected_at) VALUES (?1, ?2, ?3, ?4)",
        params![id, path, name, now],
    )?;
    Ok(ProjectRecord {
        id,
        path: path.to_string(),
        name: name.to_string(),
        selected_at: now,
    })
}

pub fn list_projects_conn(conn: &Connection) -> rusqlite::Result<Vec<ProjectRecord>> {
    ensure_tables_conn(conn)?;
    let mut stmt = conn.prepare(
        "SELECT id, path, name, selected_at FROM antigravity_projects ORDER BY selected_at DESC, path",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(ProjectRecord {
            id: row.get(0)?,
            path: row.get(1)?,
            name: row.get(2)?,
            selected_at: row.get(3)?,
        })
    })?;
    rows.collect()
}

pub fn get_project_conn(conn: &Connection, id: &str) -> rusqlite::Result<Option<ProjectRecord>> {
    ensure_tables_conn(conn)?;
    conn.query_row(
        "SELECT id, path, name, selected_at FROM antigravity_projects WHERE id = ?1",
        [id],
        |row| {
            Ok(ProjectRecord {
                id: row.get(0)?,
                path: row.get(1)?,
                name: row.get(2)?,
                selected_at: row.get(3)?,
            })
        },
    )
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        antigravity::ensure_tables_conn(&conn).unwrap();
        conn
    }
    use crate::database::dao::antigravity;

    #[test]
    fn agy_ownership_schema_idempotent_and_roundtrips() {
        let conn = mem();
        ensure_tables_conn(&conn).unwrap();
        ensure_tables_conn(&conn).unwrap();
        let rec = DeploymentRecord {
            extension_id: "skill-a".into(),
            scope: "shared".into(),
            target_key: "shared:/x".into(),
            source_digest: "s".into(),
            deployed_digest: "d".into(),
            revision: 1,
        };
        upsert_deployment_tx(&conn, &rec).unwrap();
        assert_eq!(
            get_deployment_conn(&conn, "skill-a").unwrap().as_ref(),
            Some(&rec)
        );
        let mut dup = rec.clone();
        dup.extension_id = "skill-b".into();
        assert!(
            upsert_deployment_tx(&conn, &dup).is_err(),
            "target_key 唯一约束必须生效"
        );
        set_preset_scope_conn(&conn, "p1", "skill-a", "cliOnly").unwrap();
        assert_eq!(
            get_preset_scope_conn(&conn, "p1", "skill-a")
                .unwrap()
                .as_deref(),
            Some("cliOnly")
        );
        delete_preset_scopes_conn(&conn, "p1").unwrap();
        assert!(list_preset_scopes_conn(&conn, "p1").unwrap().is_empty());
    }

    #[test]
    fn agy_project_registry_roundtrip_and_unique_path() {
        let conn = mem();
        let rec = register_project_conn(&conn, "/tmp/project-a", "project-a").unwrap();
        assert_eq!(rec.name, "project-a");
        let again = register_project_conn(&conn, "/tmp/project-a", "ignored").unwrap();
        assert_eq!(again.id, rec.id);
        assert_eq!(
            get_project_conn(&conn, &rec.id).unwrap().unwrap().path,
            "/tmp/project-a"
        );
        assert_eq!(list_projects_conn(&conn).unwrap().len(), 1);
    }
}
