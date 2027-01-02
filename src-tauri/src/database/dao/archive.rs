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
    pub form: Option<crate::session::ProcessForm>,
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

#[cfg(target_os = "macos")]
static DELETE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(target_os = "macos")]
pub(crate) fn archive_epoch() -> u64 {
    DELETE_EPOCH.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(target_os = "macos")]
pub(crate) fn register_verified(
    sessions: &[Session],
    verified: &[(&str, u32, &str)],
    epoch: u64,
    current: impl Fn(&str) -> bool,
) {
    register_verified_locked(&DB, sessions, verified, epoch, current);
}

#[cfg(target_os = "macos")]
fn register_verified_locked(
    db: &std::sync::Mutex<Connection>,
    sessions: &[Session],
    verified: &[(&str, u32, &str)],
    epoch: u64,
    current: impl Fn(&str) -> bool,
) {
    // 竞争时保留原有登记路径，本次短效事实不得排队到锁释放后再补写。
    if let Ok(conn) = db.try_lock() {
        register_current_conn(&conn, sessions, verified, epoch, current);
    } else if sessions.iter().any(|s| !s.project_path.trim().is_empty()) {
        register_sessions_conn(&db.lock().unwrap(), sessions);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn register_current_conn(
    conn: &Connection,
    sessions: &[Session],
    verified: &[(&str, u32, &str)],
    epoch: u64,
    current: impl Fn(&str) -> bool,
) -> usize {
    // 与删除共用连接锁。仅在最终仍可见的同窗上登记副本，不改动看板和文件目标。
    let mut written = register_sessions_conn(conn, sessions);
    if archive_epoch() != epoch {
        return written;
    }
    for &(sid, pid, directory) in verified {
        let Some(row) = sessions.iter().find(|s| {
            s.agent_type == AgentType::OpenCode
                && s.pid == pid
                && s.id == sid
                && s.project_path.is_empty()
        }) else {
            continue;
        };
        // 没有跨目录迁移依据。查询失败也不覆盖原记录。
        if !matches!(conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM session_archive WHERE session_id=?1 AND instance_key='' AND agent_type='opencode' AND project_path<>?2)",
            params![sid, directory], |row| row.get::<_,bool>(0)), Ok(true)) {
            continue;
        }
        let mut copy = row.clone();
        copy.project_path = directory.to_owned();
        copy.project_name = std::path::Path::new(directory)
            .file_name()
            .and_then(|p| p.to_str())
            .unwrap_or(directory)
            .to_owned();
        if current(sid) {
            written += register_sessions_conn(conn, &[copy]);
        }
    }
    written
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
        let form = match s.form {
            crate::session::ProcessForm::Cli => "cli",
            crate::session::ProcessForm::App => "app",
        };
        let existing = conn
            .query_row(
                // P3-1e：主键含 agent_type——同 session_id 的 opencode/claude 是两行，
                // 查询必须带工具条件，否则会把另一工具的归档当作本工具旧行改写。
                "SELECT title, last_status, project_path, last_seen, process_form FROM session_archive
                 WHERE session_id = ?1 AND instance_key = ?2 AND agent_type = ?3",
                params![s.id, instance_key, s.agent_type.tool_id()],
                |row| Ok((row.get::<_,Option<String>>(0)?, row.get::<_,String>(1)?, row.get::<_,String>(2)?, row.get::<_,String>(3)?, row.get::<_,Option<String>>(4)?)),
            )
            .ok();
        let status = format!("{:?}", s.status).to_lowercase();
        let (changed, stale) = match &existing {
            None => (true, true),
            Some((title, last_status, path, seen, old_form)) => (
                old_form.as_deref() != Some(form)
                    || *title != s.title
                    || *last_status != status
                    || *path != s.project_path,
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
                 project_name=?4, last_seen=?5, updated_at=?5, process_form=?9
                 WHERE session_id=?6 AND instance_key=?7 AND agent_type=?8",
                params![
                    s.title,
                    status,
                    s.project_path,
                    s.project_name,
                    now,
                    s.id,
                    instance_key,
                    s.agent_type.tool_id(),
                    form
                ],
            )
            .map(|_| written += 1)
            .ok();
        } else {
            conn.execute(
                "INSERT INTO session_archive
                 (session_id, agent_type, project_path, project_name, title, last_status,
                  first_seen, last_seen, updated_at, instance_key, process_form)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?7,?7,?8,?9)",
                params![
                    s.id,
                    s.agent_type.tool_id(),
                    s.project_path,
                    s.project_name,
                    s.title,
                    status,
                    now,
                    instance_key,
                    form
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
                first_seen, last_seen, updated_at, NULLIF(instance_key, ''), process_form
         FROM session_archive ORDER BY last_seen DESC",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(), // 表未建（老库未迁移）防御：空集
    };
    stmt.query_map([], |row| {
        Ok(SessionArchiveRow {
            form: match row.get::<_, Option<String>>(10)?.as_deref() {
                Some("cli") => Some(crate::session::ProcessForm::Cli),
                Some("app") => Some(crate::session::ProcessForm::App),
                _ => None,
            },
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

/// 按实例删除 DSH 归档。
#[cfg(test)]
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
#[cfg(test)]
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
#[cfg(test)]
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

/// **I6**：归档删除的目标条件（单条或指定工具的全部归档）。
///
/// 同一会话 ID 可跨工具、跨 DSH 实例共存，单删必须匹配完整主键。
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
    /// 缺省仅匹配空实例键。
    pub instance_key: Option<String>,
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
///  AND instance_key = ? AND (? IS NULL OR project_path = ?)`。
/// 旧记录被另一工具替换或同工具同目录更新版本
/// 后，旧确认的 DELETE 命中 0 行——新行保留，用户看到的记录没被误删。
/// 版本缺失（`None` / 空白串）**fail closed**：不发 SQL、直接 0（端点层另有 400
/// `version_required` 门；DAO 兜底保证任何调用面都不可能退回「只按身份删」）。
pub fn delete_archive_conn(conn: &Connection, target: Option<&ArchiveDeleteTarget>) -> usize {
    #[cfg(target_os = "macos")]
    if target.is_none_or(|t| t.agent_type == "opencode") {
        DELETE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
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
                    AND (?4 IS NULL OR project_path = ?4) AND instance_key = ?5",
                params![
                    target.session_id,
                    target.agent_type,
                    expected_last_seen,
                    target.project_path,
                    target.instance_key.as_deref().unwrap_or_default(),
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

    #[cfg(target_os = "macos")]
    fn register_verified_conn(
        conn: &Connection,
        sessions: &[Session],
        verified: &[(&str, u32, &str)],
        epoch: u64,
    ) -> usize {
        register_current_conn(conn, sessions, verified, epoch, |_| true)
    }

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
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_archive_sid_only_empty_session_preserves_board() {
        let conn = mem_conn();
        let rows = [sess_of("sid", "", None, AgentType::OpenCode)];
        let verified = [("sid", 7, "/native/project")];
        assert_eq!(
            register_verified_conn(&conn, &rows, &verified, archive_epoch()),
            1
        );
        assert!(rows[0].project_path.is_empty());
        assert_eq!(
            query_archive_all_conn(&conn)[0].project_path,
            "/native/project"
        );
        assert_eq!(
            register_verified_conn(&conn, &rows, &verified, archive_epoch()),
            0
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_archive_different_location_does_not_overwrite_or_cross_tools() {
        let conn = mem_conn();
        let rows = [
            sess_of("sid", "", None, AgentType::OpenCode),
            sess("sid", "/codex", None),
        ];
        assert_eq!(
            register_verified_conn(&conn, &rows, &[("sid", 7, "/old")], archive_epoch()),
            2
        );
        assert_eq!(
            register_verified_conn(&conn, &rows, &[("sid", 7, "/new")], archive_epoch()),
            0
        );
        let records = query_archive_all_conn(&conn);
        assert!(records
            .iter()
            .any(|r| r.agent_type == "opencode" && r.project_path == "/old"));
        assert!(records
            .iter()
            .any(|r| r.agent_type == "codex" && r.project_path == "/codex"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_archive_busy_connection_discards_short_lived_evidence() {
        let db = std::sync::Mutex::new(mem_conn());
        let rows = [sess_of("sid", "", None, AgentType::OpenCode)];
        let holder = db.lock().unwrap();
        register_verified_locked(
            &db,
            &rows,
            &[("sid", 7, "/project")],
            archive_epoch(),
            |_| panic!("busy evidence reused"),
        );
        assert!(query_archive_all_conn(&holder).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_archive_delete_clear_and_visibility() {
        let conn = mem_conn();
        let verified = [("sid", 7, "/native/project")];
        let rows = [sess_of("sid", "", None, AgentType::OpenCode)];
        let epoch = archive_epoch();
        assert_eq!(register_verified_conn(&conn, &[], &verified, epoch), 0);
        assert_eq!(
            register_verified_conn(&conn, &rows, &[("sid", 8, "/other")], epoch),
            0
        );
        assert_eq!(register_verified_conn(&conn, &rows, &verified, epoch), 1);
        let old = query_archive_all_conn(&conn).pop().unwrap();
        let target = ArchiveDeleteTarget {
            session_id: "sid".into(),
            agent_type: "opencode".into(),
            instance_key: None,
            project_path: Some(old.project_path),
            expected_last_seen: Some(old.last_seen),
        };
        assert_eq!(delete_archive_conn(&conn, Some(&target)), 1);
        assert_eq!(register_verified_conn(&conn, &rows, &verified, epoch), 0);
        let epoch = archive_epoch();
        assert_eq!(delete_archive_conn(&conn, None), 0);
        assert_eq!(register_verified_conn(&conn, &rows, &verified, epoch), 0);
        assert_eq!(
            register_current_conn(&conn, &rows, &verified, archive_epoch(), |_| false),
            0
        );
        assert!(query_archive_all_conn(&conn).is_empty());
    }

    #[test]
    fn form_change_refreshes_archive_without_waiting_for_age_threshold() {
        let c = mem_conn();
        let mut row = sess_of("shared", "/work", None, AgentType::Codex);
        row.form = crate::session::ProcessForm::App;
        assert_eq!(register_sessions_conn(&c, std::slice::from_ref(&row)), 1);
        assert_eq!(query_archive_all_conn(&c)[0].form, Some(row.form));
        row.form = crate::session::ProcessForm::Cli;
        assert_eq!(register_sessions_conn(&c, std::slice::from_ref(&row)), 1);
        assert_eq!(query_archive_all_conn(&c)[0].form, Some(row.form));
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
                    instance_key: None,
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
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: "shared".into(),
                    instance_key: None,
                    agent_type: "claude".into(),
                    project_path: None,
                    expected_last_seen: Some(claude.last_seen.clone())
                })
            ),
            1
        );
        let rows = query_archive_all_conn(&conn);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].agent_type, "opencode");
        // 按工具批删剩余归档。
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    session_id: String::new(),
                    instance_key: None,
                    agent_type: "opencode".into(),
                    project_path: None,
                    expected_last_seen: None
                })
            ),
            1
        );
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
                        instance_key: None,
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

    /// 旧记录被移除后，另一工具复用相同 ID，旧确认不得误删新行。
    #[test]
    fn stale_identity_delete_after_tool_replacement_affects_zero_rows() {
        let conn = mem_conn();
        // 旧行：s1 属于 codex（sess() 默认工具）。
        register_sessions_conn(&conn, &[sess("s1", "/tmp/a", Some("旧"))]);
        let old_version = query_archive_all_conn(&conn)[0].last_seen.clone();
        assert_eq!(delete_archive_conn(&conn, None), 1);
        let mut replaced = sess("s1", "/tmp/a", Some("新"));
        replaced.agent_type = AgentType::Kimi;
        assert_eq!(register_sessions_conn(&conn, &[replaced]), 1);
        // 故意使两行版本相同，证明仅凭工具身份就能挡住旧确认。
        conn.execute("UPDATE session_archive SET last_seen = ?1", [&old_version])
            .unwrap();
        let new_version = old_version.clone();
        assert_eq!(
            delete_archive_conn(
                &conn,
                Some(&ArchiveDeleteTarget {
                    instance_key: None,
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
                    instance_key: None,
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
                    instance_key: None,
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
                    instance_key: None,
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
                    instance_key: None,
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
                    instance_key: None,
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
    fn versioned_delete_is_scoped_to_dsh_instance() {
        let conn = mem_conn();
        for id in ["a", "b"] {
            let mut session = sess_of("shared", "/tmp/a", None, AgentType::Dsh);
            session.dsh_instance_id = Some(id.into());
            assert_eq!(register_sessions_conn(&conn, &[session]), 1);
        }
        conn.execute("UPDATE session_archive SET last_seen = 'same'", [])
            .unwrap();
        let mut target = ArchiveDeleteTarget {
            session_id: "shared".into(),
            instance_key: None,
            agent_type: "dsh".into(),
            project_path: None,
            expected_last_seen: Some("same".into()),
        };
        assert_eq!(delete_archive_conn(&conn, Some(&target)), 0);
        target.instance_key = Some("a".into());
        assert_eq!(delete_archive_conn(&conn, Some(&target)), 1);
        assert_eq!(delete_archive_conn(&conn, Some(&target)), 0);
        assert_eq!(delete_instance_archive_conn(&conn, "shared", "b"), 1);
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
