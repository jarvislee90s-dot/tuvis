//! 历史会话归档 DAO（spec：2026-09-20-mobile-archive-history §5）。
//! 登记制：只收 兔维斯 运行期间上过板的会话（活板扫描旁路 upsert），不做任何
//! 死会话文件扫描（扫描预算契约 L1/L3 零触碰）。读取侧懒加载（历史页请求时），
//! 写放大守卫：字段无变化且 last_seen 距上次写入 <60s → 零写事务（fsync 风暴
//! 防护，口径同 dao::session::update_session_status 的 LAST_SEEN_REFRESH 模式）。
use rusqlite::{params, Connection};

use crate::database::connection::DB;
use crate::session::{AgentType, Session};

/// last_seen 刷新间隔（秒）：静止活会话至多每 60s 落一次盘
const ARCHIVE_REFRESH_SECS: i64 = 60;

/// 归档行（查询投影；first_seen/last_seen/updated_at 均 RFC3339 UTC）
#[derive(Debug, Clone)]
pub struct SessionArchiveRow {
    pub session_id: String,
    pub dsh_instance_id: Option<String>,
    pub agent_type: String,
    pub project_path: String,
    pub project_name: String,
    pub title: Option<String>,
    pub last_status: String,
    pub first_seen: String,
    pub last_seen: String,
    pub updated_at: String,
}

/// tool_id 反查 AgentType（登记存 tool_id 字符串，激活回退构造 Session 时用）
pub fn agent_type_from_tool_id(tool: &str) -> Option<AgentType> {
    match tool {
        "claude" => Some(AgentType::Claude),
        "codex" => Some(AgentType::Codex),
        "opencode" => Some(AgentType::OpenCode),
        "openclaw" => Some(AgentType::OpenClaw),
        "kimi" => Some(AgentType::Kimi),
        "workbuddy" => Some(AgentType::WorkBuddy),
        "zcode" => Some(AgentType::ZCode),
        "dsh" => Some(AgentType::Dsh),
        _ => None,
    }
}

fn last_seen_stale(last_seen: &str) -> bool {
    match chrono::DateTime::parse_from_rfc3339(last_seen) {
        Ok(t) => {
            chrono::Utc::now()
                .signed_duration_since(t.with_timezone(&chrono::Utc))
                .num_seconds()
                > ARCHIVE_REFRESH_SECS
        }
        Err(_) => true, // 畸形值按需刷新处理（刷新写库即自愈）
    }
}

/// 批量登记（全局 DB；挂点：adapter::get_all_sessions_commit 尾部——Important-2 提交段专属）。
/// 返回实际写入行数（测试与调试观测用）。**纯读消费入参，不改扫描产物**。
pub fn register_sessions(sessions: &[Session]) {
    let conn = DB.lock().unwrap();
    register_sessions_conn(&conn, sessions);
}

/// 同上（连接注入版）。无 project_path 会话跳过（无法 resume，归档无价值——spec §5）
pub fn register_sessions_conn(conn: &Connection, sessions: &[Session]) -> usize {
    let mut written = 0usize;
    for s in sessions {
        if s.project_path.trim().is_empty() {
            continue;
        }
        let instance_key = if s.agent_type == AgentType::Dsh {
            let Some(id) = s.dsh_instance_id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            id
        } else {
            ""
        };
        let existing: Option<(Option<String>, String, String, String)> = conn
            .query_row(
                // P3-1e：主键含 agent_type——同 session_id 的 opencode/claude 是两行，
                // 查询必须带工具条件，否则会把另一工具的归档当作本工具旧行改写。
                "SELECT title, last_status, project_path, last_seen FROM session_archive
                 WHERE session_id = ?1 AND instance_key = ?2 AND agent_type = ?3",
                params![s.id, instance_key, s.agent_type.tool_id()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .ok();
        let status = format!("{:?}", s.status).to_lowercase();
        let (changed, stale) = match &existing {
            None => (true, true),
            Some((title, last_status, path, seen)) => (
                *title != s.title || *last_status != status || *path != s.project_path,
                last_seen_stale(seen),
            ),
        };
        if !changed && !stale {
            continue; // 守卫：零写事务
        }
        let now = chrono::Utc::now().to_rfc3339();
        // UPDATE/INSERT 显式两分支而非 INSERT OR REPLACE——后者会整行重置 first_seen；
        // UPDATE 分支不触碰 first_seen 列（天然保留原值），INSERT 分支三时间列同刻
        if existing.is_some() {
            conn.execute(
                // WHERE 带 agent_type（与主键一致）：只更新本工具的行，绝不动同 ID 的
                // 另一工具归档；agent_type 是匹配键，不再重复写入 SET。
                "UPDATE session_archive SET title=?1, last_status=?2, project_path=?3,
                 project_name=?4, last_seen=?5, updated_at=?5
                 WHERE session_id=?6 AND instance_key=?7 AND agent_type=?8",
                params![
                    s.title,
                    status,
                    s.project_path,
                    s.project_name,
                    now,
                    s.id,
                    instance_key,
                    s.agent_type.tool_id()
                ],
            )
            .map(|_| written += 1)
            .ok();
        } else {
            conn.execute(
                "INSERT INTO session_archive
                 (session_id, agent_type, project_path, project_name, title, last_status,
                  first_seen, last_seen, updated_at, instance_key)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?7,?7,?8)",
                params![
                    s.id,
                    s.agent_type.tool_id(),
                    s.project_path,
                    s.project_name,
                    s.title,
                    status,
                    now,
                    instance_key
                ],
            )
            .map(|_| written += 1)
            .ok();
        }
    }
    written
}

/// 全量归档行（last_seen DESC）。数据量为 兔维斯 运行期会话量级（小），端点在内存
/// 做窗口过滤与活板排除（spec §6.1：缝保持「无参取数」最简形态）
pub fn query_archive_all() -> Vec<SessionArchiveRow> {
    let conn = DB.lock().unwrap();
    query_archive_all_conn(&conn)
}

/// 同上（连接注入版）
pub fn query_archive_all_conn(conn: &Connection) -> Vec<SessionArchiveRow> {
    let mut stmt = match conn.prepare(
        "SELECT session_id, agent_type, project_path, project_name, title, last_status,
                first_seen, last_seen, updated_at, NULLIF(instance_key, '')
         FROM session_archive ORDER BY last_seen DESC",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(), // 表未建（老库未迁移）防御：空集
    };
    stmt.query_map([], |row| {
        Ok(SessionArchiveRow {
            session_id: row.get(0)?,
            agent_type: row.get(1)?,
            project_path: row.get(2)?,
            project_name: row.get(3)?,
            title: row.get(4)?,
            last_status: row.get(5)?,
            first_seen: row.get(6)?,
            last_seen: row.get(7)?,
            updated_at: row.get(8)?,
            dsh_instance_id: row.get(9)?,
        })
    })
    .map(|rows| rows.filter_map(Result::ok).collect())
    .unwrap_or_default()
}

/// 删除归档（None=清空全部）。返回删除行数。
/// P3-1e：远端删除缝（`ArchiveDeleteFn`）仍只带 session_id——按 id 删除会同时移除
/// 同 ID 其它工具的空实例键归档行（主键已含 agent_type，工具级删除走
/// [`delete_archive_conn`] 的 `agent_type` 参数）。
pub fn delete_archive(session_id: Option<&str>) -> usize {
    let conn = DB.lock().unwrap();
    delete_archive_conn(&conn, session_id, None)
}

/// 同上（连接注入版）
pub(crate) fn delete_instance_archive_conn(
    conn: &Connection,
    session_id: &str,
    instance_id: &str,
) -> usize {
    conn.execute(
        "DELETE FROM session_archive WHERE session_id = ?1 AND instance_key = ?2 AND agent_type = 'dsh'",
        params![session_id, instance_id],
    )
    .unwrap_or(0)
}

/// 裸 session_id（空实例键）删除的唯一性判定结果（P3 收官 Task 7b）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeleteArchivedByBareSessionOutcome {
    /// 已完成删除；携带实际删除行数（0 = 无可删）。
    Deleted(usize),
    /// 同一 SID 的空实例键归档命中多行（跨工具共存）：未删除任何行，
    /// 调用方必须要求 `agent_type` 消歧。
    Ambiguous(usize),
}

/// 裸 session_id 的归档删除（单事务，P3 收官 Task 7b）。
///
/// 统计与删除在同一个 `BEGIN IMMEDIATE` 写事务内完成，消除旧实现
/// 「先统计、后删除」两段式之间的竞态：
/// - 命中 0 行 → `Deleted(0)`；
/// - 命中 1 行 → 读出该行完整主键（`session_id` + `instance_key` + `agent_type`），
///   按**完整主键**删除（绝不按裸 id 扩大删除面），返回实际删除行数；
/// - 命中 >1 行 → `Ambiguous(命中数)`，**不删任何行**。
///
/// 事务提交后才返回；任何 SQLite 错误原样向上传播（调用方映射受控 500），
/// 绝不折成 `deleted: 0`。
pub(crate) fn delete_archived_by_bare_session_id_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<DeleteArchivedByBareSessionOutcome> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM session_archive WHERE session_id = ?1 AND instance_key = ''",
        params![session_id],
        |r| r.get(0),
    )?;
    let outcome = match count {
        0 => DeleteArchivedByBareSessionOutcome::Deleted(0),
        1 => {
            let (sid, instance_key, agent_type): (String, String, String) = tx.query_row(
                "SELECT session_id, instance_key, agent_type FROM session_archive
                 WHERE session_id = ?1 AND instance_key = ''",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let deleted = tx.execute(
                "DELETE FROM session_archive
                 WHERE session_id = ?1 AND instance_key = ?2 AND agent_type = ?3",
                params![sid, instance_key, agent_type],
            )?;
            DeleteArchivedByBareSessionOutcome::Deleted(deleted)
        }
        n => DeleteArchivedByBareSessionOutcome::Ambiguous(n as usize),
    };
    tx.commit()?;
    Ok(outcome)
}

/// 删除归档（None=该 session 的全部空实例键行；`agent_type` = Some 时只删该工具的行，
/// 用于同 ID 跨工具共存后的工具消歧）。返回删除行数
pub fn delete_archive_conn(
    conn: &Connection,
    session_id: Option<&str>,
    agent_type: Option<&str>,
) -> usize {
    match session_id {
        Some(id) => conn
            .execute(
                "DELETE FROM session_archive
                 WHERE session_id = ?1 AND instance_key = ''
                   AND (?2 IS NULL OR agent_type = ?2)",
                params![id, agent_type],
            )
            .unwrap_or(0),
        None => conn.execute("DELETE FROM session_archive", []).unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{AgentType, Session, SessionStatus};

    fn mem_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn
    }

    fn sess(id: &str, cwd: &str, title: Option<&str>) -> Session {
        sess_of(id, cwd, title, AgentType::Codex)
    }

    fn sess_of(id: &str, cwd: &str, title: Option<&str>, agent_type: AgentType) -> Session {
        Session {
            id: id.into(),
            agent_type,
            project_name: "proj-x".into(),
            project_path: cwd.into(),
            title: title.map(Into::into),
            git_branch: None,
            github_url: None,
            status: SessionStatus::Waiting,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-09-20T00:00:00Z".into(),
            pid: 7,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: crate::session::ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    #[test]
    fn register_then_query_roundtrip() {
        let conn = mem_conn();
        let n = register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("标题"))]);
        assert_eq!(n, 1);
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r.session_id, "s1");
        assert_eq!(r.agent_type, "codex");
        assert_eq!(r.project_path, "/tmp/a");
        assert_eq!(r.project_name, "proj-x");
        assert_eq!(r.title.as_deref(), Some("标题"));
        assert_eq!(r.last_status, "waiting");
        assert_eq!(r.first_seen, r.last_seen); // 首次登记两者同刻
    }

    #[test]
    fn register_skips_empty_cwd() {
        let conn = mem_conn();
        let n = register_sessions_conn(&conn, &[sess("s1", "", None)]);
        assert_eq!(n, 0);
        assert!(query_archive_all_conn(&conn).is_empty());
    }

    #[test]
    fn guard_no_rewrite_when_unchanged() {
        let conn = mem_conn();
        register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("t"))]);
        let before = conn.total_changes();
        let n = register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("t"))]);
        assert_eq!(n, 0); // 字段无变化且 last_seen 新鲜（<60s）→ 零写事务
        assert_eq!(conn.total_changes(), before);
    }

    #[test]
    fn field_change_forces_rewrite_and_first_seen_survives() {
        let conn = mem_conn();
        register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("t"))]);
        let first = query_archive_all_conn(&conn)[0].first_seen.clone();
        let n = register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("新标题"))]);
        assert_eq!(n, 1);
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title.as_deref(), Some("新标题"));
        assert_eq!(rows[0].first_seen, first); // first_seen 不随 upsert 重置
    }

    #[test]
    fn delete_single_and_all() {
        let conn = mem_conn();
        register_sessions_conn(
            &conn,
            &[sess("s1", "/tmp/a", None), sess("s2", "/tmp/b", None)],
        );
        assert_eq!(delete_archive_conn(&conn, Some("s1"), None), 1);
        assert_eq!(query_archive_all_conn(&conn).len(), 1);
        assert_eq!(delete_archive_conn(&conn, None, None), 1);
        assert!(query_archive_all_conn(&conn).is_empty());
    }

    #[test]
    fn same_session_id_across_tools_coexists_and_updates_never_cross() {
        let conn = mem_conn();
        // P3-1e 验收：同 session_id、空 instance_key、不同 agent_type 共存两行，互不覆盖
        assert_eq!(
            register_sessions_conn(
                &conn,
                &[sess_of(
                    "shared",
                    "/tmp/claude",
                    Some("claude 标题"),
                    AgentType::Claude
                )]
            ),
            1
        );
        assert_eq!(
            register_sessions_conn(
                &conn,
                &[sess_of(
                    "shared",
                    "/tmp/opencode",
                    Some("opencode 标题"),
                    AgentType::OpenCode
                )]
            ),
            1
        );
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 2, "同 ID 的两个工具必须共存两行");
        let claude = rows
            .iter()
            .find(|r| r.agent_type == "claude")
            .expect("claude 行");
        let opencode = rows
            .iter()
            .find(|r| r.agent_type == "opencode")
            .expect("opencode 行");
        assert_eq!(claude.project_path, "/tmp/claude");
        assert_eq!(claude.title.as_deref(), Some("claude 标题"));
        assert_eq!(opencode.project_path, "/tmp/opencode");
        assert_eq!(opencode.title.as_deref(), Some("opencode 标题"));

        // 只更新 claude 行（目录/标题变化）：opencode 行保持原值
        assert_eq!(
            register_sessions_conn(
                &conn,
                &[sess_of(
                    "shared",
                    "/tmp/claude-renamed",
                    Some("claude 新标题"),
                    AgentType::Claude
                )]
            ),
            1
        );
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 2);
        let claude = rows
            .iter()
            .find(|r| r.agent_type == "claude")
            .expect("claude 行");
        let opencode = rows
            .iter()
            .find(|r| r.agent_type == "opencode")
            .expect("opencode 行");
        assert_eq!(claude.project_path, "/tmp/claude-renamed");
        assert_eq!(claude.title.as_deref(), Some("claude 新标题"));
        assert_eq!(opencode.project_path, "/tmp/opencode");
        assert_eq!(opencode.title.as_deref(), Some("opencode 标题"));

        // 工具消歧删除：只删指定工具的行，另一侧仍在
        assert_eq!(
            delete_archive_conn(&conn, Some("shared"), Some("claude")),
            1
        );
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].agent_type, "opencode");
        // 不带工具 = 该 ID 全部空实例键行（既有远端删除缝语义）
        assert_eq!(delete_archive_conn(&conn, Some("shared"), None), 1);
        assert!(query_archive_all_conn(&conn).is_empty());
    }

    #[test]
    fn agent_type_reverse_mapping() {
        assert!(matches!(
            agent_type_from_tool_id("claude"),
            Some(AgentType::Claude)
        ));
        assert!(matches!(
            agent_type_from_tool_id("dsh"),
            Some(AgentType::Dsh)
        ));
        assert!(agent_type_from_tool_id("unknown-tool").is_none());
    }

    /// Task 7b：裸 SID 删除单事务——0 行/1 行/>1 行三态，且任何 SQLite 错误向上传播。
    #[test]
    fn bare_session_delete_single_transaction_outcomes() {
        let conn = mem_conn();
        // 0 行：无可删。
        assert_eq!(
            delete_archived_by_bare_session_id_conn(&conn, "absent").unwrap(),
            DeleteArchivedByBareSessionOutcome::Deleted(0)
        );
        // 1 行：按完整主键删除，只删该行（同库其它行保留）。
        register_sessions_conn(
            &conn,
            &[
                sess_of("bare-one", "/tmp/a", Some("t1"), AgentType::Codex),
                sess_of("bare-two", "/tmp/b", Some("t2"), AgentType::Kimi),
            ],
        );
        assert_eq!(
            delete_archived_by_bare_session_id_conn(&conn, "bare-one").unwrap(),
            DeleteArchivedByBareSessionOutcome::Deleted(1)
        );
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id, "bare-two");
        // >1 行：多义信号，一行未删。
        register_sessions_conn(
            &conn,
            &[
                sess_of("shared-bare", "/tmp/c", Some("c"), AgentType::Claude),
                sess_of("shared-bare", "/tmp/d", Some("d"), AgentType::OpenCode),
            ],
        );
        assert_eq!(
            delete_archived_by_bare_session_id_conn(&conn, "shared-bare").unwrap(),
            DeleteArchivedByBareSessionOutcome::Ambiguous(2)
        );
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 3, "多义时不得删除任何行");
        assert_eq!(
            rows.iter()
                .filter(|row| row.session_id == "shared-bare")
                .count(),
            2
        );
    }

    /// Task 7b：SQLite 错误向上传播（不折成 `deleted: 0`）。
    #[test]
    fn bare_session_delete_propagates_sqlite_errors() {
        let conn = mem_conn();
        conn.execute_batch("DROP TABLE session_archive").unwrap();
        let error = delete_archived_by_bare_session_id_conn(&conn, "any")
            .expect_err("表缺失必须向上传播 SQLite 错误");
        assert!(
            error.to_string().to_lowercase().contains("session_archive")
                || error.to_string().to_lowercase().contains("no such table"),
            "错误必须来自真实查询失败: {error}"
        );
    }
}
