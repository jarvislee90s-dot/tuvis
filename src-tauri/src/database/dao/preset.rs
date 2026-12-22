use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::database::connection::DB;

/// 预设 id 进程序列号：时间戳只有毫秒粒度，同毫秒连续创建会撞 UNIQUE（实测 flake），追加序列保证唯一
static PRESET_ID_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetRecord {
    pub id: String,
    pub name: String,
    pub description: String,
    pub scope: String, // "universal" | "tool"
    pub bound_tool: Option<String>,
    pub items: Vec<PresetItemRecord>,
    /// Antigravity Skill 条目的作用域（extensionId -> shared/cliOnly）；无则该键缺席。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_scopes: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetItemRecord {
    pub extension_id: String,
    pub kind: String,
    pub extension_name: String,
}

pub fn create_preset_with_meta(
    name: &str,
    description: &str,
    scope: &str,
    bound_tool: Option<&str>,
    items: &[(String, String)],
) -> Result<String, String> {
    let conn = DB.lock().unwrap();
    let seq = PRESET_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("preset-{}-{}", chrono::Utc::now().timestamp_millis(), seq);
    let now = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO presets (id, name, description, scope, bound_tool, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, name, description, scope, bound_tool, now],
    )
    .map_err(|e| e.to_string())?;
    insert_items(&conn, &id, items)?;
    Ok(id)
}

/// 旧入口委托：默认通用预设（前端 M2 前的兼容层）
pub fn create_preset(name: &str, items: &[(String, String)]) -> Result<String, String> {
    create_preset_with_meta(name, "", "universal", None, items)
}

fn insert_items(
    conn: &rusqlite::Connection,
    id: &str,
    items: &[(String, String)],
) -> Result<(), String> {
    for (ext_id, kind) in items {
        let item_id = format!("{}-{}", id, ext_id);
        conn.execute(
            "INSERT INTO preset_items (id, preset_id, extension_id, kind) VALUES (?1, ?2, ?3, ?4)",
            params![item_id, id, ext_id, kind],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn update_preset(
    id: &str,
    name: &str,
    description: &str,
    scope: &str,
    bound_tool: Option<&str>,
    items: &[(String, String)],
) -> Result<(), String> {
    let conn = DB.lock().unwrap();
    // 事务（评审裁决 4）：UPDATE→清 items→重插 的中途失败会留下半截预设
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("DB_PRESET_UPDATE_FAIL: 更新预设失败: {}", e))?;
    let n = tx
        .execute(
            "UPDATE presets SET name=?2, description=?3, scope=?4, bound_tool=?5 WHERE id=?1",
            params![id, name, description, scope, bound_tool],
        )
        .map_err(|e| format!("DB_PRESET_UPDATE_FAIL: 更新预设失败: {}", e))?;
    if n == 0 {
        return Err(format!("DB_PRESET_MISSING:{}: 预设不存在", id));
    }
    tx.execute("DELETE FROM preset_items WHERE preset_id = ?1", [id])
        .map_err(|e| format!("DB_PRESET_UPDATE_FAIL: 更新预设失败: {}", e))?;
    insert_items(&tx, id, items)?;
    tx.commit()
        .map_err(|e| format!("DB_PRESET_UPDATE_FAIL: 更新预设失败: {}", e))?;
    Ok(())
}

fn validate_antigravity_scopes(
    scopes: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    for (ext_id, scope) in scopes {
        if ext_id.trim().is_empty() {
            return Err("ANTIGRAVITY_INVALID_SCOPE: empty extension id".to_string());
        }
        if scope != "shared" && scope != "cliOnly" {
            return Err(format!("ANTIGRAVITY_INVALID_SCOPE: {scope}"));
        }
    }
    Ok(())
}

/// R2：预设主体、资源条目、Antigravity 作用域映射在同一 SQLite 事务写入。
/// 任一 scope 非法时先于事务拒绝，主表/条目/作用域全部不变。
pub fn create_preset_with_scopes_conn(
    conn: &rusqlite::Connection,
    name: &str,
    description: &str,
    scope: &str,
    bound_tool: Option<&str>,
    items: &[(String, String)],
    antigravity_scopes: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<String, String> {
    if let Some(scopes) = antigravity_scopes {
        validate_antigravity_scopes(scopes)?;
    }
    let seq = PRESET_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("preset-{}-{}", chrono::Utc::now().timestamp_millis(), seq);
    let now = chrono::Utc::now().to_rfc3339();
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("DB_PRESET_CREATE_FAIL: preset create failed: {}", e))?;
    tx.execute(
        "INSERT INTO presets (id, name, description, scope, bound_tool, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, name, description, scope, bound_tool, now],
    )
    .map_err(|e| e.to_string())?;
    insert_items(&tx, &id, items)?;
    crate::database::dao::antigravity::ensure_tables_conn(&tx).map_err(|e| e.to_string())?;
    if let Some(scopes) = antigravity_scopes {
        for (ext_id, scope) in scopes {
            tx.execute(
                "INSERT INTO antigravity_preset_scopes (preset_id, extension_id, scope) VALUES (?1, ?2, ?3)",
                params![id, ext_id, scope],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    tx.commit()
        .map_err(|e| format!("DB_PRESET_CREATE_FAIL: preset create failed: {}", e))?;
    Ok(id)
}

pub fn create_preset_with_scopes(
    name: &str,
    description: &str,
    scope: &str,
    bound_tool: Option<&str>,
    items: &[(String, String)],
    antigravity_scopes: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<String, String> {
    let conn = DB.lock().unwrap();
    create_preset_with_scopes_conn(
        &conn,
        name,
        description,
        scope,
        bound_tool,
        items,
        antigravity_scopes,
    )
}

/// R2：更新预设主体/条目/作用域同事务；非法 scope 先拒绝，三个表全部不变。
pub fn update_preset_with_scopes_conn(
    conn: &rusqlite::Connection,
    id: &str,
    name: &str,
    description: &str,
    scope: &str,
    bound_tool: Option<&str>,
    items: &[(String, String)],
    antigravity_scopes: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<(), String> {
    if let Some(scopes) = antigravity_scopes {
        validate_antigravity_scopes(scopes)?;
    }
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("DB_PRESET_UPDATE_FAIL: 更新预设失败: {}", e))?;
    let n = tx
        .execute(
            "UPDATE presets SET name=?2, description=?3, scope=?4, bound_tool=?5 WHERE id=?1",
            params![id, name, description, scope, bound_tool],
        )
        .map_err(|e| format!("DB_PRESET_UPDATE_FAIL: 更新预设失败: {}", e))?;
    if n == 0 {
        return Err(format!("DB_PRESET_MISSING:{}: 预设不存在", id));
    }
    tx.execute("DELETE FROM preset_items WHERE preset_id = ?1", [id])
        .map_err(|e| format!("DB_PRESET_UPDATE_FAIL: 更新预设失败: {}", e))?;
    insert_items(&tx, id, items)?;
    crate::database::dao::antigravity::ensure_tables_conn(&tx).map_err(|e| e.to_string())?;
    // 未提交作用域（None）：保留仍在预设内的 Skill 已有作用域，只清理已移除项目。
    tx.execute(
        "DELETE FROM antigravity_preset_scopes
         WHERE preset_id = ?1
           AND extension_id NOT IN (
               SELECT extension_id FROM preset_items WHERE preset_id = ?1 AND kind = 'skill'
           )",
        [id],
    )
    .map_err(|e| e.to_string())?;
    // 明确提交映射（Some，含空映射）：以提交内容为准，区分「未提交」与「明确清空」。
    if let Some(scopes) = antigravity_scopes {
        tx.execute(
            "DELETE FROM antigravity_preset_scopes WHERE preset_id = ?1",
            [id],
        )
        .map_err(|e| e.to_string())?;
        for (ext_id, sc) in scopes {
            tx.execute(
                "INSERT INTO antigravity_preset_scopes (preset_id, extension_id, scope) VALUES (?1, ?2, ?3)",
                params![id, ext_id, sc],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    tx.commit()
        .map_err(|e| format!("DB_PRESET_UPDATE_FAIL: 更新预设失败: {}", e))?;
    Ok(())
}

pub fn update_preset_with_scopes(
    id: &str,
    name: &str,
    description: &str,
    scope: &str,
    bound_tool: Option<&str>,
    items: &[(String, String)],
    antigravity_scopes: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<(), String> {
    let conn = DB.lock().unwrap();
    update_preset_with_scopes_conn(
        &conn,
        id,
        name,
        description,
        scope,
        bound_tool,
        items,
        antigravity_scopes,
    )
}

pub fn get_preset(preset_id: &str) -> Option<PresetRecord> {
    let conn = DB.lock().unwrap();
    conn.query_row(
        "SELECT id, name, description, scope, bound_tool FROM presets WHERE id = ?1",
        [preset_id],
        |row| {
            Ok(PresetRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                scope: row.get(3)?,
                bound_tool: row.get(4)?,
                items: Vec::new(),
                antigravity_scopes: None,
            })
        },
    )
    .ok()
    .map(|mut p| {
        p.items = load_items(&conn, &p.id);
        let scopes = get_preset_antigravity_scopes(&conn, &p.id);
        p.antigravity_scopes = (!scopes.is_empty()).then(|| scopes.into_iter().collect());
        p
    })
}

/// 连接版读取（调用方已持 DB 锁/事务时使用，避免嵌套锁死锁）。
pub fn get_preset_conn(conn: &rusqlite::Connection, preset_id: &str) -> Option<PresetRecord> {
    let mut p: PresetRecord = conn
        .query_row(
            "SELECT id, name, description, scope, bound_tool FROM presets WHERE id = ?1",
            [preset_id],
            |row| {
                Ok(PresetRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    description: row.get(2)?,
                    scope: row.get(3)?,
                    bound_tool: row.get(4)?,
                    items: Vec::new(),
                    antigravity_scopes: None,
                })
            },
        )
        .ok()?;
    p.items = load_items(conn, &p.id);
    let scopes = get_preset_antigravity_scopes(conn, &p.id);
    p.antigravity_scopes = (!scopes.is_empty()).then(|| scopes.into_iter().collect());
    Some(p)
}

pub fn get_preset_items_conn_checked(
    conn: &rusqlite::Connection,
    preset_id: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt =
        conn.prepare("SELECT extension_id, kind FROM preset_items WHERE preset_id = ?1")?;
    let rows = stmt.query_map([preset_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

pub fn get_preset_items_conn(
    conn: &rusqlite::Connection,
    preset_id: &str,
) -> Vec<(String, String)> {
    conn.prepare("SELECT extension_id, kind FROM preset_items WHERE preset_id = ?1")
        .ok()
        .and_then(|mut stmt| {
            stmt.query_map([preset_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .ok()
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
        })
        .unwrap_or_default()
}

pub fn list_presets() -> Vec<PresetRecord> {
    let conn = DB.lock().unwrap();
    let presets: Vec<PresetRecord> = conn
        .prepare(
            "SELECT id, name, description, scope, bound_tool FROM presets ORDER BY created_at DESC",
        )
        .ok()
        .map(|mut stmt| {
            stmt.query_map([], |row| {
                Ok(PresetRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    description: row.get(2)?,
                    scope: row.get(3)?,
                    bound_tool: row.get(4)?,
                    items: Vec::new(),
                    antigravity_scopes: None,
                })
            })
            .ok()
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
        })
        .unwrap_or_default();

    presets
        .into_iter()
        .map(|mut p| {
            p.items = load_items(&conn, &p.id);
            let scopes = get_preset_antigravity_scopes(&conn, &p.id);
            p.antigravity_scopes = (!scopes.is_empty()).then(|| scopes.into_iter().collect());
            p
        })
        .collect()
}

fn load_items(conn: &rusqlite::Connection, id: &str) -> Vec<PresetItemRecord> {
    conn.prepare(
        "SELECT pi.extension_id, pi.kind, e.name FROM preset_items pi LEFT JOIN extensions e ON pi.extension_id = e.id WHERE pi.preset_id = ?1",
    )
    .ok()
    .and_then(|mut stmt| {
        stmt.query_map([id], |row| {
            Ok(PresetItemRecord {
                extension_id: row.get(0)?,
                kind: row.get(1)?,
                extension_name: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            })
        })
        .ok()
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
    })
    .unwrap_or_default()
}

pub fn delete_preset(preset_id: &str) -> Result<(), String> {
    let conn = DB.lock().unwrap();
    // 事务（评审裁决 4）：三条 DELETE 半截失败会留下孤儿 items/applications
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("DB_PRESET_DELETE_FAIL: 删除预设失败: {}", e))?;
    tx.execute("DELETE FROM preset_items WHERE preset_id = ?1", [preset_id])
        .map_err(|e| format!("DB_PRESET_DELETE_FAIL: 删除预设失败: {}", e))?;
    tx.execute(
        "DELETE FROM preset_applications WHERE preset_id = ?1",
        [preset_id],
    )
    .map_err(|e| format!("DB_PRESET_DELETE_FAIL: 删除预设失败: {}", e))?;
    crate::database::dao::antigravity::ensure_tables_conn(&tx).map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM antigravity_preset_scopes WHERE preset_id = ?1",
        [preset_id],
    )
    .map_err(|e| format!("DB_PRESET_DELETE_FAIL: 删除预设失败: {}", e))?;
    tx.execute("DELETE FROM presets WHERE id = ?1", [preset_id])
        .map_err(|e| format!("DB_PRESET_DELETE_FAIL: 删除预设失败: {}", e))?;
    tx.commit()
        .map_err(|e| format!("DB_PRESET_DELETE_FAIL: 删除预设失败: {}", e))?;
    Ok(())
}

pub fn get_preset_items(preset_id: &str) -> Vec<(String, String)> {
    let conn = DB.lock().unwrap();
    conn.prepare("SELECT extension_id, kind FROM preset_items WHERE preset_id = ?1")
        .ok()
        .map(|mut stmt| {
            stmt.query_map([preset_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .ok()
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

pub fn record_preset_application(
    preset_id: &str,
    tool_id: &str,
    active: bool,
) -> Result<(), String> {
    let conn = DB.lock().unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let id = format!("{}-{}", preset_id, tool_id);
    conn.execute(
        "INSERT OR REPLACE INTO preset_applications (id, preset_id, agent_tool_id, applied_at, active) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, preset_id, tool_id, now, active as i64],
    ).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn record_preset_application_subagent(
    preset_id: &str,
    tool_id: &str,
    sub_agent_id: &str,
    active: bool,
) -> Result<(), String> {
    let conn = DB.lock().unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let id = format!("{}-{}-{}", preset_id, tool_id, sub_agent_id);
    conn.execute(
        "INSERT OR REPLACE INTO preset_applications (id, preset_id, agent_tool_id, sub_agent_id, applied_at, active) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, preset_id, tool_id, sub_agent_id, now, active as i64],
    ).map_err(|e| e.to_string())?;
    Ok(())
}

/// 保存/更新 Antigravity 预设作用域（同事务：先清后插）；非 Antigravity 项忽略。
pub fn set_preset_antigravity_scopes(
    conn: &rusqlite::Connection,
    preset_id: &str,
    scopes: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    crate::database::dao::antigravity::ensure_tables_conn(conn).map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM antigravity_preset_scopes WHERE preset_id = ?1",
        [preset_id],
    )
    .map_err(|e| e.to_string())?;
    for (ext_id, scope) in scopes {
        if scope != "shared" && scope != "cliOnly" {
            return Err(format!("ANTIGRAVITY_INVALID_SCOPE: {scope}"));
        }
        conn.execute(
            "INSERT INTO antigravity_preset_scopes (preset_id, extension_id, scope) VALUES (?1, ?2, ?3)",
            params![preset_id, ext_id, scope],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 读取预设的 Antigravity 作用域表。
pub fn get_preset_antigravity_scopes(
    conn: &rusqlite::Connection,
    preset_id: &str,
) -> Vec<(String, String)> {
    crate::database::dao::antigravity::list_preset_scopes_conn(conn, preset_id).unwrap_or_default()
}
