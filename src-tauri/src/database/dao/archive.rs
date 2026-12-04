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

/// 批量登记（全局 DB；挂点：adapter::get_all_sessions_inner 尾部）。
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
        let existing: Option<(Option<String>, String, String, String)> = conn
            .query_row(
                "SELECT title, last_status, project_path, last_seen FROM session_archive WHERE session_id = ?",
                [&s.id],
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
                "UPDATE session_archive SET title=?1, last_status=?2, project_path=?3,
                 project_name=?4, agent_type=?5, last_seen=?6, updated_at=?6 WHERE session_id=?7",
                params![
                    s.title,
                    status,
                    s.project_path,
                    s.project_name,
                    s.agent_type.tool_id(),
                    now,
                    s.id
                ],
            )
            .map(|_| written += 1)
            .ok();
        } else {
            conn.execute(
                "INSERT INTO session_archive
                 (session_id, agent_type, project_path, project_name, title, last_status,
                  first_seen, last_seen, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?7,?7)",
                params![
                    s.id,
                    s.agent_type.tool_id(),
                    s.project_path,
                    s.project_name,
                    s.title,
                    status,
                    now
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
                first_seen, last_seen, updated_at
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
        })
    })
    .map(|rows| rows.filter_map(Result::ok).collect())
    .unwrap_or_default()
}

/// **I6**：归档删除的目标条件（单条或指定工具的全部归档）。
///
/// 为什么不能再只有 `session_id`：`session_archive.session_id` 是主键，但
/// `agent_type` 可被 `register_sessions_conn` 的原地 UPDATE 改变——用户看到并确认的
/// 是「某工具的那条记录」，若删除时只按 session_id，就可能删掉「同 session_id 已被
/// 另一工具替换」的新行。删除条件必须复现用户看到且仍匹配的身份：
/// - `agent_type` 必填（由端点层强制）：工具是身份的必需维度；
/// - `project_path` 可选：调用方带了就参与条件（目录也是「用户看到的那条」的一部分），
///   没带则不参与——保持旧数据的可删性（早期行可能没有可靠 project_path）。
///
/// **T01（2026-12-04）**：单条删除还必须复现「用户看到并确认的**原记录版本**」。
/// 同工具同目录重新注册时 `register_sessions_conn` 的 UPDATE 分支只改
/// title/status/path/last_seen，身份三元组（session_id + agent_type + project_path）
/// 完全不变——只按身份删除会误删用户没看到过的新版本。版本列选 `last_seen`：
/// ① 它就是历史页回执/详情页展示、用户确认时看到的 `lastSeenAt` 原文，无需另造
/// 版本号；② 注册路径每次真实 UPDATE 都会写 `last_seen = now`，天然单调前进；
/// ③ 是归档行唯一的「内容代际」时间戳（first_seen 不随 UPDATE 变，updated_at 与
/// last_seen 同批同值，用 last_seen 语义最直白）。
///
/// 核验与删除必须是**同一条 SQL**（原子）：先 SELECT 再 DELETE 会在两语句之间留下
/// 替换窗口，等于没修。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveDeleteTarget {
    /// 空字符串表示该工具的全部归档；单条删除的会话 ID 必须非空。
    pub session_id: String,
    /// 用户看到并确认的工具身份（必填——由端点校验，DAO 不再允许空）
    pub agent_type: String,
    /// 用户看到的项目目录（可选；提供即参与条件）
    pub project_path: Option<String>,
    /// 用户看到并确认的行版本（= 归档行 `last_seen` 原文）。单条删除必填：
    /// `None` / 空白串 → fail closed（0 行，不发 DELETE）。批量清空路径不适用
    /// （`session_id` 为空的分支不读本字段）。
    pub expected_last_seen: Option<String>,
}

/// 删除归档：`None` = 清空全部；`Some(target)` 按工具限删，会话 ID 非空时
/// 只删身份仍匹配的那一行。返回删除行数（0 = 旧记录已被替换/本就缺失）。
pub fn delete_archive(target: Option<&ArchiveDeleteTarget>) -> usize {
    let conn = DB.lock().unwrap();
    delete_archive_conn(&conn, target)
}

/// 同上（连接注入版）。单条删除是「身份 + 版本核验 + 删除」同一语句：
/// `DELETE ... WHERE session_id = ? AND agent_type = ? AND last_seen = ?
///  AND (? IS NULL OR project_path = ?)`。
/// 旧记录被 `register_sessions_conn` UPDATE 换成另一工具（或同工具同目录的新版本）
/// 后，旧确认的 DELETE 命中 0 行——新行保留，用户看到的记录没被误删。
/// 版本缺失（`None` / 空白串）**fail closed**：不发 SQL、直接 0（端点层另有 400
/// `version_required` 门；DAO 兜底保证任何调用面都不可能退回「只按身份删」）。
pub fn delete_archive_conn(conn: &Connection, target: Option<&ArchiveDeleteTarget>) -> usize {
    match target {
        Some(target) if target.session_id.is_empty() => conn
            .execute(
                "DELETE FROM session_archive WHERE agent_type = ?1",
                params![target.agent_type],
            )
            .unwrap_or(0),
        Some(target) => {
            let Some(expected_last_seen) = target
                .expected_last_seen
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            else {
                return 0; // 缺版本：不猜，零删除
            };
            // 一条 SQL 同时核验身份与版本；目录用「NULL 则不参与」保持可选语义
            conn.execute(
                "DELETE FROM session_archive
                  WHERE session_id = ?1 AND agent_type = ?2 AND last_seen = ?3
                    AND (?4 IS NULL OR project_path = ?4)",
                params![
                    target.session_id,
                    target.agent_type,
                    expected_last_seen,
                    target.project_path
                ],
            )
            .unwrap_or(0)
        }
        None => conn.execute("DELETE FROM session_archive", []).unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{AgentType, Session, SessionStatus};

    fn mem_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn);
        conn
    }

    fn sess(id: &str, cwd: &str, title: Option<&str>) -> Session {
        Session {
            id: id.into(),
            agent_type: AgentType::Codex,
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
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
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
        let version = query_archive_all_conn(&conn)
            .into_iter()
            .find(|r| r.session_id == "s1")
            .map(|r| r.last_seen)
            .expect("s1 归档行必须存在");
        // I6：单删必须带工具身份（同 session_id 的工具被替换后旧删除不得命中）。
        // T01：还必须带用户确认的行版本（last_seen 原文）。
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: "s1".into(),
                    agent_type: "codex".into(),
                    project_path: None,
                    expected_last_seen: Some(version),
                })
            ),
            1
        );
        assert_eq!(query_archive_all_conn(&conn).len(), 1);
        // 批量清空仍保留（不带身份/版本条件；端点层另有身份门）。
        assert_eq!(delete_archive_conn(&conn, None), 1);
        assert!(query_archive_all_conn(&conn).is_empty());
    }

    /// **T01 fail closed**：单条删除缺版本（`None`）或空白版本 → DAO 直接 0 行，
    /// 归档行原样保留（任何调用面都不能退回「只按身份删」）。
    #[test]
    fn single_delete_without_version_is_fail_closed() {
        let conn = mem_conn();
        register_sessions_conn(&conn, &[sess("s1", "/tmp/a", None)]);
        for missing in [None, Some(""), Some("   ")] {
            assert_eq!(
                delete_archive_conn(
                    &conn,
                    Some(&ArchiveDeleteTarget {
                        session_id: "s1".into(),
                        agent_type: "codex".into(),
                        project_path: None,
                        expected_last_seen: missing.map(Into::into),
                    })
                ),
                0,
                "缺版本必须零删除（fail closed）"
            );
            assert_eq!(query_archive_all_conn(&conn).len(), 1, "归档行不得被删");
        }
    }

    /// **I6 反例（生产 DAO 入口）**：先用生产注册路径把旧行 UPDATE 成另一工具，
    /// 再执行「旧确认」的删除——必须影响 0 行，新行完整保留。
    ///
    /// T01 修正：旧身份夹具必须是**当时真实写入的工具**（`sess()` 默认 codex）。
    /// 旧版这里写 `"claude"`，而注册的旧行从来不是 claude——断言虽然也是 0 行，
    /// 但证明的是「从未存在的身份」，不是「工具被替换后的旧身份」，属于假绿。
    #[test]
    fn stale_identity_delete_after_tool_replacement_affects_zero_rows() {
        let conn = mem_conn();
        // 旧行：s1 属于 codex（sess() 默认工具）。
        register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("旧"))]);
        let old_version = query_archive_all_conn(&conn)[0].last_seen.clone();
        // 版本列是 now() 原文；睡 2ms 保证「新版 != 旧版」不依赖时钟巧合。
        std::thread::sleep(std::time::Duration::from_millis(2));
        // 同 SID 换工具：生产 register 的 UPDATE 分支原地改写 agent_type。
        let mut replaced = sess("s1", "/tmp/a", Some("新"));
        replaced.agent_type = AgentType::Kimi;
        assert_eq!(register_sessions_conn(&conn, &[replaced]), 1);
        let new_version = query_archive_all_conn(&conn)[0].last_seen.clone();
        assert_ne!(new_version, old_version, "前置：UPDATE 必须推进版本");
        // 旧确认（仍认为它是 codex，且版本停在旧值）→ 身份/版本都不再匹配，0 行。
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: "s1".into(),
                    agent_type: "codex".into(),
                    project_path: None,
                    expected_last_seen: Some(old_version),
                })
            ),
            0
        );
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 1, "新行必须仍在");
        assert_eq!(rows[0].agent_type, "kimi");
        // 正确身份 + 当前版本（用户看到的当前工具）删除恰好一次。
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: "s1".into(),
                    agent_type: "kimi".into(),
                    project_path: None,
                    expected_last_seen: Some(new_version),
                })
            ),
            1
        );
        assert!(query_archive_all_conn(&conn).is_empty());
    }

    /// **T01（计划新增）**：同工具同目录换版本——注册 UPDATE 只改 title/status，
    /// 身份三元组（sid + tool + dir）完全不变，只有 `last_seen` 前进。
    /// 旧确认版本必须 0 行，新版本行保留；当前版本删除恰好 1 行。
    #[test]
    fn stale_version_delete_after_same_tool_replacement_affects_zero_rows() {
        let conn = mem_conn();
        assert_eq!(
            register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("旧标题"))]),
            1
        );
        let old_version = query_archive_all_conn(&conn)[0].last_seen.clone();
        // 版本列的时钟精度是微秒级；睡 2ms 让「新版一定大于旧版」不依赖巧合。
        std::thread::sleep(std::time::Duration::from_millis(2));
        // 同工具同目录重新注册：title 变化触发真实 UPDATE（身份三元组不变）。
        assert_eq!(
            register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("新标题"))]),
            1,
            "前置：注册 UPDATE 分支必须真正改写行"
        );
        let current = query_archive_all_conn(&conn);
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].agent_type, "codex", "前置：工具未变");
        assert_eq!(current[0].project_path, "/tmp/a", "前置：目录未变");
        assert_eq!(
            current[0].title.as_deref(),
            Some("新标题"),
            "前置：内容已换成新版本"
        );
        let new_version = current[0].last_seen.clone();
        assert_ne!(new_version, old_version, "前置：版本必须前进");

        // 旧确认（身份全对、版本已旧）→ 0 行；旧实现（不带版本条件）会误删新版本。
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: "s1".into(),
                    agent_type: "codex".into(),
                    project_path: Some("/tmp/a".into()),
                    expected_last_seen: Some(old_version),
                })
            ),
            0,
            "旧版本删除必须影响 0 行"
        );
        assert_eq!(query_archive_all_conn(&conn).len(), 1, "新版本行必须保留");

        // 当前版本 → 恰好删除一次。
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: "s1".into(),
                    agent_type: "codex".into(),
                    project_path: Some("/tmp/a".into()),
                    expected_last_seen: Some(new_version),
                })
            ),
            1
        );
        assert!(query_archive_all_conn(&conn).is_empty());
    }

    /// **I6**：提供 project_path 时它参与条件——同工具但目录已变（记录被替换成
    /// 另一个项目的同名会话）同样影响 0 行。
    #[test]
    fn project_path_participates_when_provided() {
        let conn = mem_conn();
        register_sessions_conn(&conn, &[sess("s1", "/tmp/a", None)]);
        let version = query_archive_all_conn(&conn)[0].last_seen.clone();
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: "s1".into(),
                    agent_type: "codex".into(),
                    project_path: Some("/tmp/other".into()),
                    expected_last_seen: Some(version.clone()),
                })
            ),
            0
        );
        assert_eq!(query_archive_all_conn(&conn).len(), 1);
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: "s1".into(),
                    agent_type: "codex".into(),
                    project_path: Some("/tmp/a".into()),
                    expected_last_seen: Some(version),
                })
            ),
            1
        );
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
}
