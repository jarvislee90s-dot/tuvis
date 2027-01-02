// OpenCode 会话解析器 — 基于 SQLite 数据库（opencode.db）
// OpenCode 1.17+ 使用 SQLite 替代分散 JSON 文件，此模块查询数据库获取会话状态
//
// R1（2026-11-10）：活跃卡来源从「归一化 cwd 配最新 200 行 + project worktree 回退」的
// 目录猜测改为「已核验窗口观察」——观察由异步采集层（monitor::opencode_observation，
// TUI 只读插件按需同步读 router.current()）预先采好，本解析器只消费快照：
// - `Opened{session_id}`（新鲜确认态）→ 双端按原窗出卡，不从默认库推测同源内容。
// - `Retained{session_id}`（过期的最后确认记录）→ 保留观察但不产活跃卡；
// - `Home`（首页）→ 不产卡（权威「无会话」）；
// - `Unknown`（无观察/进程退出/同 PID 换代/过期且无确认打开历史）→ 不产卡也不冒充
//   旧会话（读不到保持未知；代际守卫在观察解析层逐拍校验进程身份）。
// cwd / 最新历史行 / project worktree / active API 一律不再用于产活跃卡
// （历史与未读语义保留：历史会话仍可按确认 ID 读取，未读卡由 adapter 层合并不变）。

use crate::adapter::AgentProcess;
use crate::monitor::opencode_observation::ResolvedObservation;
use crate::session::{jump_supported_for, AgentType, Session, SessionStatus};
use log::{debug, info};
use rusqlite::Connection;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

/// message.data JSON 结构（1.x）
#[derive(Deserialize)]
struct MessageData {
    role: Option<String>,
    error: Option<ErrorData>,
}

/// message.data.error JSON 结构（1.x 取证样本：`{"name":"APIError","data":{…}}`，
/// 本机 10 条：9×APIError 401 + 1×MessageAbortedError）
#[derive(Deserialize)]
struct ErrorData {
    name: Option<String>,
    data: Option<ErrorDataInner>,
}

/// error.data JSON 结构（1.x，API 错误详情等）
#[derive(Deserialize)]
struct ErrorDataInner {
    message: Option<String>,
}

/// session_message.data.error JSON 结构（2.x，D0-2 实证 11 条）：
/// `{"type":"aborted"|"provider.error","message":"…"}`——**键名从 1.x 的 `name`
/// 改为 `type`，message 由 `data.message` 提升为顶层**（D0 定案 §D0-2）
#[derive(Deserialize)]
struct V2ErrorData {
    #[serde(rename = "type")]
    error_type: Option<String>,
    message: Option<String>,
}

/// session_message.data 顶层（2.x）：`finish` 读取见 `get_session_tail_v2`
///（该处直接取原始 `serde_json::Value`，故此处不重复声明字段）
#[derive(Deserialize)]
struct V2MessageData {
    #[serde(default)]
    content: Vec<serde_json::Value>,
    error: Option<V2ErrorData>,
    /// v2 的 user 消息文本在 `data.text` 顶层、**无 content[]**（D0-4 迁移形态
    /// 对比 + content.rs v2 reader 同口径）——卡片消息行的 user 尾取此键
    #[serde(default)]
    text: Option<String>,
}

/// 末条消息失败错误的摘要（§4.3 前置规则：状态判定 + 卡片消息行展示）
struct LastError {
    name: String,
    message: Option<String>,
}

/// part.data JSON 结构（1.x）
#[derive(Deserialize)]
struct PartData {
    #[serde(rename = "type")]
    part_type: Option<String>,
    text: Option<String>,
}

/// 库 schema 分派（D0-4 定案）：**整库按表存在性分派，prefer v2**。
///
/// 2.x 的 1.x→2.x 迁移是**单向且完备**的——`session_v2` 是 `session` 的超集
/// （本机 72 条 1.x 会话 id 交集 72/72、仅 v1 有 0 条），消息同样全含
/// （898/898），且 1.x 消息内容已投影进 v2 的 `data.content[]`（reasoning/text/
/// tool 三类齐全）。故 v2 表对两个时代的会话都完整可用，无需按行混合分派；
/// 三张 v1 表在 2.x 下**冻结**（max(time_updated) 停在迁移时刻）。
/// 表不存在（纯 1.x 环境）→ 走 v1 旧路径，零回归。
#[derive(Clone, Copy, PartialEq, Eq)]
struct Schema {
    is_v2: bool,
}

/// 2.x 判据单点（评审 P2 收口，2026-10-03）：`session_v2` 表存在
/// （`session_message` 与其同生共死）。parser 与 remote::content 的 schema 分派
/// 共用此函数——双实现漂移会让状态与内容走不同 schema。
pub(crate) fn schema_is_v2(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_v2'",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

/// 2.6.6 判据单点：`session_part` 表存在时，assistant 部件拆分存储在该表，
/// `session_message.data.content` 可为空数组。parser 与 remote::content 共用此函数。
pub(crate) fn has_session_part_table(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_part')",
        [],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

impl Schema {
    /// 2.x 判据 = `session_v2` 表存在（[`schema_is_v2`] 单点）
    fn detect(conn: &Connection) -> Self {
        Schema {
            is_v2: schema_is_v2(conn),
        }
    }

    /// 会话表名（列表 / 主查 / 项目兜底三处 SQL 共用）
    fn session_table(&self) -> &'static str {
        if self.is_v2 {
            "session_v2"
        } else {
            "session"
        }
    }
}

/// 会话行（主匹配 / 项目兜底两处 SQL 的同形产物）——打包传参，避免逐字段透传
struct SessionRow {
    id: String,
    directory: String,
    title: Option<String>,
    time_updated: i64,
}

/// **测试可见性缝（R03-3 / Major 2）**：真实 SQLite 夹具 → Session 的解析产物，
/// 供跨模块端到端用例（`inject::queue`）使用。生产路径不受影响。
#[cfg(test)]
pub(crate) fn get_opencode_sessions_with_db_for_test(
    db_path: &Path,
    processes: &[AgentProcess],
    opened_session_id: &str,
) -> Vec<Session> {
    // 单窗口夹具显式提供已打开的会话，不从目录或更新时间推断。
    let [process] = processes else {
        panic!("单窗口测试需要且仅需要一个进程")
    };
    let observation = ResolvedObservation::Opened {
        session_id: opened_session_id.to_owned(),
        directory: None,
    };
    get_opencode_sessions_with_db(db_path, processes, &[(process.pid, observation)])
}

/// macOS / Windows 原窗只使用本批宿主事实与观察器。默认库有同 SID 也无法证明
/// 归属，故首次只发布路由事实，标题、消息、时间和运行态等待同窗投影。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn scan_windows(
    processes: &[AgentProcess],
    captured: &HashMap<u32, (i64, u64)>,
    view: &super::opencode_observation::ObservationView,
    now_ms: i64,
    previous: Option<&crate::adapter::scan_bus::Snapshot>,
) -> (Vec<Session>, crate::adapter::opencode::OpenCodeWindows) {
    use super::opencode_observation::{resolve_with, windows_window_key};
    use crate::adapter::opencode::{OpenCodeWindow, OpenCodeWindows};
    use crate::services::opencode_native::binding_gate::LockedWindow;

    let mut windows = OpenCodeWindows {
        unstable: view.unstable,
        ..Default::default()
    };
    let mut sessions = Vec::new();
    if !view.unstable {
        for process in processes {
            let pid = process.pid;
            let Some(&(started, creation)) = captured.get(&pid) else {
                continue;
            };
            let Some(obs) = view.observations.get(&pid) else {
                continue;
            };
            if obs.pid != pid
                || started <= 0
                || creation == 0
                || obs.process_creation != Some(creation)
                || obs.boot_id.is_empty()
                || view.claims.get(&pid) != Some(&obs.boot_id)
                || view.disconnected.contains_key(&pid)
            {
                continue;
            }
            let ResolvedObservation::Opened {
                session_id,
                directory,
            } = resolve_with(
                Some(obs),
                now_ms,
                Some(started),
                view.claims.get(&pid).map(String::as_str),
            )
            else {
                continue;
            };
            if session_id.trim().is_empty() {
                continue;
            }
            let directory = directory.filter(|path| Path::new(path).is_absolute());
            let window = LockedWindow {
                pid,
                started_at_ms: started,
                boot: Some(obs.boot_id.clone()),
            };
            let identity = windows_window_key(&window, creation);
            sessions.push(Session {
                id: session_id.clone(),
                agent_type: AgentType::OpenCode,
                project_name: directory
                    .as_deref()
                    .and_then(|path| Path::new(path).file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                project_path: directory.clone().unwrap_or_default(),
                title: None,
                git_branch: None,
                github_url: None,
                // 与原生列表契约一致，Idle 仅为 wire 占位，runtimeStateKnown=false。
                status: SessionStatus::Idle,
                turn_termination: Default::default(),
                last_message: None,
                last_message_role: None,
                last_message_subagent_report: false,
                flap_from_subagent_activity: false,
                last_activity_at: String::new(),
                pid,
                cpu_usage: process.cpu_usage,
                active_subagent_count: 0,
                form: process.form,
                jump_supported: jump_supported_for(process.form),
                unread: false,
                unread_turned_green_at_ms: None,
                dsh_instance_id: None,
                dsh_subagent: None,
            });
            if !windows.active.iter().any(|w| w.identity == identity) {
                windows.active.push(OpenCodeWindow {
                    identity,
                    pid,
                    process_creation: creation,
                    boot: obs.boot_id.clone(),
                    session_id,
                    directory,
                    revision: 0,
                    runtime_state_known: false,
                    summary_state: Default::default(),
                    display_lease: None,
                });
            }
        }
    }

    if let Some(previous) = previous {
        retain_disconnected(&mut windows, captured, view, now_ms, previous);
    }
    (sessions, windows)
}

/// 只核对前帧原窗的存续，不解析会话、不读取数据库，也不生成活动行。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn retain_disconnected(
    windows: &mut crate::adapter::opencode::OpenCodeWindows,
    captured: &HashMap<u32, (i64, u64)>,
    view: &super::opencode_observation::ObservationView,
    now_ms: i64,
    previous: &crate::adapter::scan_bus::Snapshot,
) {
    windows.unstable = view.unstable;
    // 失联只能延续上一帧已经发布的同窗同会话内容。Home、换代、明确退窗均移除。
    let prior = &previous.opencode_windows;
    let active = previous
        .data
        .sessions
        .iter()
        .filter_map(|row| prior.for_session(row).map(|window| (window, row)));
    for (w, old) in active.chain(prior.disconnected.iter().map(|(w, row)| (w, row))) {
        if captured
            .get(&w.pid)
            .is_some_and(|&(_, creation)| creation != w.process_creation)
        {
            continue;
        }
        let retained = view
            .disconnected
            .get(&w.pid)
            .or_else(|| view.observations.get(&w.pid))
            .is_some_and(|obs| {
                obs.pid == w.pid
                    && obs.boot_id == w.boot
                    && obs.process_creation == Some(w.process_creation)
                    && view.claims.get(&w.pid).is_none_or(|claim| *claim == w.boot)
                    && match &obs.route {
                        ResolvedObservation::Retained { session_id, .. } => {
                            *session_id == w.session_id
                        }
                        ResolvedObservation::Opened { session_id, .. } => {
                            *session_id == w.session_id
                                && (!captured.contains_key(&w.pid)
                                    || now_ms.saturating_sub(obs.observed_at_ms)
                                        > super::opencode_observation::OBSERVATION_FRESH_MS)
                        }
                        _ => false,
                    }
            });
        if view.unstable || retained {
            let mut row = old.clone();
            row.jump_supported = false;
            row.turn_termination = Default::default();
            let mut window = w.clone();
            window.runtime_state_known = false;
            window.summary_state = window.summary_state.retained();
            window.clear_revoked_display(&mut row);
            windows.disconnected.push((window, row));
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub fn get_opencode_sessions(processes: &[AgentProcess]) -> Vec<Session> {
    if processes.is_empty() {
        return Vec::new();
    }
    let captured = processes
        .iter()
        .filter_map(|process| {
            Some((
                process.pid,
                (
                    super::opencode_observation::process_fact(process.pid)?,
                    crate::services::opencode_native::process_creation(process.pid)?,
                ),
            ))
        })
        .collect();
    scan_windows(
        processes,
        &captured,
        &super::opencode_observation::consistent_view(),
        chrono::Utc::now().timestamp_millis(),
        None,
    )
    .0
}

#[cfg(not(any(windows, target_os = "macos")))]
/// 获取 OpenCode 会话（生产入口：DB 固定在 ~/.local/share/opencode/opencode.db）。
/// 扫描预算豁免说明（monitor::session_scan）：SQLite 查询即按会话 ID 点查、零进程已
/// 空判早退（L1），无"全量历史重扫"问题，故不接 L2/L3。
///
/// R1：活跃卡只能来自「已核验窗口观察的 sessionID」——观察由异步采集层
/// （monitor::opencode_observation）预先采好，本入口只同步消费快照。
pub fn get_opencode_sessions(processes: &[AgentProcess]) -> Vec<Session> {
    let Some(h) = dirs::home_dir() else {
        return Vec::new();
    };
    let observations = crate::monitor::opencode_observation::resolved_for_processes(processes);
    get_opencode_sessions_with_db(
        &h.join(".local")
            .join("share")
            .join("opencode")
            .join("opencode.db"),
        processes,
        &observations,
    )
}

/// 历史 SQLite 读取链，仅供其它平台及已明确指定同源数据库的测试使用。
/// `observations` = 各 TUI 进程（按 pid）的已核验窗口观察；
/// Opened → 按 ID 出卡；Retained/Home/Unknown/无观察 → 不产活跃卡。
#[cfg_attr(
    all(not(test), any(windows, target_os = "macos")),
    expect(
        dead_code,
        reason = "双端原窗无默认库同源证据，保留其它平台的历史读取入口"
    )
)]
fn get_opencode_sessions_with_db(
    db_path: &Path,
    processes: &[AgentProcess],
    observations: &[(u32, ResolvedObservation)],
) -> Vec<Session> {
    get_opencode_sessions_with_db_and_evidence(
        db_path,
        processes,
        observations,
        &DisplayEvidence::default(),
    )
}

/// 同源证据注入版（独立窗检验）：`evidence.strict_same_source=true` 时，
/// 未核验 SID 的标题/最近消息保持未知，不从默认库内容回退。
fn get_opencode_sessions_with_db_and_evidence(
    db_path: &Path,
    processes: &[AgentProcess],
    observations: &[(u32, ResolvedObservation)],
    evidence: &DisplayEvidence,
) -> Vec<Session> {
    if processes.is_empty() {
        return Vec::new();
    }

    if !db_path.exists() {
        debug!("OpenCode database not found: {:?}", db_path);
        return Vec::new();
    }

    // 只读连接 + busy_timeout（共享 helper，P1-4 消根：opencode/workbuddy 同规）
    let conn = match super::sqlite::open_readonly_with_timeout(db_path) {
        Some(c) => c,
        None => {
            debug!("Failed to open OpenCode database: {:?}", db_path);
            return Vec::new();
        }
    };

    // schema 分派（D0-4 定案）：2.x（session_v2 在场）走 v2 表（超集，两时代通吃）；
    // 纯 1.x 环境走旧表。此后所有 SQL 的表名经 schema 取，分派一次贯穿全程。
    let schema = Schema::detect(&conn);
    debug!(
        "OpenCode schema: {} (table={})",
        if schema.is_v2 { "v2" } else { "v1" },
        schema.session_table()
    );

    let mut sessions = Vec::new();
    for process in processes {
        // R1：活跃卡唯一来源 = 已核验窗口观察，按 pid 对位。
        // 无观察项（未登记/采集层失败）与 Unknown 同义：不产卡、不猜。
        let Some((_, obs)) = observations.iter().find(|(pid, _)| *pid == process.pid) else {
            continue;
        };
        // 只有新鲜观察可作为活跃卡来源。Retained 只是最后确认的记录，
        // 不能证明窗口仍停留在该会话；采集层继续保留它以便后续恢复。
        let (session_id, _obs_directory) = match obs {
            ResolvedObservation::Opened {
                session_id,
                directory,
            } => (session_id, directory),
            // Home = 权威「无会话」（确认 Home 才移除卡）；Unknown = 未知/退出/换代。
            // 两者都不产卡，也不得从同目录/最新历史补造当前会话（R1 附件约束 3/6/8）
            _ => continue,
        };
        // 按 ID 点读会话行（历史读路径回归保留：v1/v2 schema 分派与行构造不变）
        let row = conn
            .prepare(&format!(
                "SELECT id, directory, title, time_updated FROM {} WHERE id = ?1",
                schema.session_table()
            ))
            .ok()
            .and_then(|mut stmt| {
                stmt.query_row([session_id.as_str()], |row| {
                    Ok(SessionRow {
                        id: row.get(0)?,
                        directory: row.get(1)?,
                        title: row.get(2)?,
                        time_updated: row.get(3)?,
                    })
                })
                .ok()
            });
        let Some(row) = row else {
            debug!(
                "OpenCode observed session not found in db (pid={}): {session_id}",
                process.pid
            );
            continue;
        };
        if let Some(session) =
            build_session_from_row_with_evidence(&conn, schema, &row, None, process, evidence)
        {
            sessions.push(session);
        }
    }

    info!(
        "OpenCode: {} sessions from {} processes",
        sessions.len(),
        processes.len()
    );
    sessions
}

/// 展示来源证据：只有被证明与当前窗口同源的标题/摘要才可上面板。
///
/// 窗口观察（`Opened{session_id}`）只证明「这扇窗此刻停在这个 SID」，不证明这个 SID
/// 属于本解析器读数所依赖的那份默认 SQLite 库——独立 `--server`（B1）窗口里同 SID
/// 会话的标题/最近消息来自另一数据源。缺同源证据时展示字段保持未知（留空），由
/// `remote` 层已核验的同窗原生投影单独回填；绝不把默认库内容盲抄上卡
/// （阶段计划 P1-2：「绝不把默认 SQLite 数据库的标题或状态盲抄到未核验的观察卡上」）。
#[derive(Clone, Debug, Default)]
struct DisplayEvidence {
    /// 已通过同窗、同服务只读投影核验的展示字段（B1 / A 原生路径）；
    /// key = 会话 ID，value = (title, last_message)。
    verified: HashMap<String, (Option<String>, Option<String>)>,
    /// 是否处于「独立窗观察」模式：该模式下，未出现在 `verified` 中的 SID 展示字段
    /// 一律留空。默认 false = 历史读路径零回归（默认库就是本数据源）。
    strict_same_source: bool,
}

impl DisplayEvidence {
    #[cfg(test)]
    fn unverified() -> Self {
        Self {
            verified: HashMap::new(),
            strict_same_source: true,
        }
    }
    #[cfg(test)]
    fn verify(&mut self, sid: &str, title: Option<String>, message: Option<String>) {
        self.verified.insert(sid.to_string(), (title, message));
    }
    fn fields_for(
        &self,
        sid: &str,
        db_title: Option<String>,
        db_message: Option<String>,
    ) -> (Option<String>, Option<String>) {
        if !self.strict_same_source {
            return (db_title, db_message);
        }
        self.verified.get(sid).cloned().unwrap_or((None, None))
    }
}

/// 由会话行构造 Session（展示字段带同源证据门）
fn build_session_from_row_with_evidence(
    conn: &Connection,
    schema: Schema,
    row: &SessionRow,
    project_name_override: Option<&str>,
    process: &AgentProcess,
    evidence: &DisplayEvidence,
) -> Option<Session> {
    let (session_id, directory, title, time_updated) = (
        row.id.as_str(),
        row.directory.as_str(),
        row.title.as_deref(),
        row.time_updated,
    );
    // 会话尾部信号（§4.3）先算——v2 的 error 查询按尾信号分派（TurnFailed 时
    // 回看最近 assistant，见 get_last_message_info_v2 的 error_lookback）：
    // - v1：末条 part + 所属 role；仅 text/patch 尾按需查 step 部件（旧链不变的
    //   user 尾短路优化）
    // - v2：末条 session_message 的 type + data.finish + data.outcome + content[]
    //   尾元素（D0-1：v2 无 step 部件，`data.finish` 取代 step-finish；工具名键
    //   为 name）
    let tail = if schema.is_v2 {
        get_session_tail_v2(conn, session_id)
            .map(|t| tail_signal_v2(&t))
            .unwrap_or(TailSignal::Fallback)
    } else {
        get_session_tail_part(conn, session_id)
            .map(|t| {
                let ptype = t
                    .part
                    .get("type")
                    .and_then(|x| x.as_str())
                    .unwrap_or_default();
                let has_step = t.message_role.as_deref() != Some("user")
                    && (ptype == "text" || ptype == "patch")
                    && message_has_step_part(conn, &t.message_id);
                tail_part_signal(&t.part, t.message_role.as_deref(), has_step)
            })
            .unwrap_or(TailSignal::Fallback)
    };
    // 消息读取按 schema 分派（v2 走 session_message 内联 content[]；v1 走 message+part）
    let (last_role, last_message, last_error) = if schema.is_v2 {
        get_last_message_info_v2(conn, session_id, tail == TailSignal::TurnFailed)
    } else {
        get_last_message_info(conn, session_id)
    };
    let last_msg_time = if schema.is_v2 {
        get_last_message_time_v2(conn, session_id)
    } else {
        get_last_message_time(conn, session_id)
    };

    // §4.3 前置规则优先：末条消息失败/中止判定高于尾部部件信号
    let status = failed_request_status(last_error.as_ref().map(|e| e.name.as_str()))
        .unwrap_or_else(|| {
            determine_opencode_status(
                process.cpu_usage,
                last_role.as_deref(),
                last_msg_time,
                time_updated,
                tail,
            )
        });
    // R03-2/R03-3：回合结束证据（只填宿主已有事实，不改颜色）
    // - abort 错误名（1.x MessageAbortedError / 2.x aborted）→ Aborted；
    // - 其余 provider/未知 error → Failed（该类回合状态本就是 Waiting，仍零自动出站）；
    // - **只有明确成功尾部**（`TailSignal::TurnDone`：2.x idle outcome=succeeded /
    //   1.x step-finish(stop) / 2.x text+finish=stop）且末条是 assistant → `Completed`；
    // - `TailSignal::Fallback`（无可判信号，含 assistant 纯文本尾 + 缺 finish）
    //   **不再**推导 `Completed` → `Unknown`：那只是启发式绿，不是完成声明。
    // - 其余（运行中 / 待决问答 / TurnFailed 残余面 / user 尾停车）→ Unknown。
    let turn_termination = match last_error.as_ref() {
        Some(e) if is_abort_error(&e.name) => crate::session::TurnTermination::Aborted,
        Some(_) => crate::session::TurnTermination::Failed,
        None => {
            if tail == TailSignal::TurnFailed {
                // 2.x idle 非成功收尾（宿主报告的失败收尾）
                crate::session::TurnTermination::Failed
            } else if tail == TailSignal::TurnDone
                && status == SessionStatus::Idle
                && last_role.as_deref() == Some("assistant")
            {
                // 明确成功尾部（宿主报告 turn 已收尾）
                crate::session::TurnTermination::Completed
            } else {
                // Fallback / Running / WaitingForUser / user 尾：无完成声明
                crate::session::TurnTermination::Unknown
            }
        }
    };
    let last_activity_at = ms_to_iso(time_updated);

    // 同源证据门：严模式下只有被证明同窗同服务的标题/摘要才上卡；默认库标题、
    // 最近消息一律不进入独立窗卡（缺证据保持未知，等原生投影回填）。
    // 状态/时间戳仍走默认库既有链（与既有语义零回归，本门只管展示字段）。
    let (title_value, db_message_value) =
        evidence.fields_for(session_id, title.map(str::to_string), last_message.clone());
    let title = title_value.unwrap_or_default();
    let project_name = project_name_override
        .map(String::from)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            directory
                .rsplit(['/', '\\'])
                .find(|s| !s.is_empty())
                .unwrap_or("Unknown")
                .to_string()
        });
    let display_message = match &last_error {
        // 失败请求：错误摘要进消息行（与完成绿/中止一眼可辨，spec §4.3）；
        // 主动中止（1.x MessageAbortedError / 2.x aborted）不标注（不提示裁决，
        // 维持原展示）
        Some(e) if !is_abort_error(&e.name) => Some(format!(
            "❌ {}: {}",
            if e.name.is_empty() { "Error" } else { &e.name },
            e.message.as_deref().unwrap_or("")
        )),
        _ => db_message_value.or_else(|| {
            if !title.is_empty() {
                Some(title.clone())
            } else {
                None
            }
        }),
    };

    // #151 回报打标（时间关联，全工具化）：仅绿会话且末条非空才付锚收集成本。
    // opencode 锚 = 子会话 time_updated（原始活动毫秒，不走 collect 视图——90s
    // 活跃窗滞后会漏掉「刚完成」的子代理）；父侧 = 本行 time_updated（与
    // last_activity_at 同源）。SQLite 查询即最新（豁免 L2/L3），绿会话闸住成本。
    let last_message_subagent_report =
        matches!(status, SessionStatus::Idle | SessionStatus::Finished)
            && display_message.as_deref().is_some_and(|m| !m.is_empty())
            && crate::monitor::subagents::opencode::child_updated_anchors_conn(conn, session_id)
                .iter()
                .any(|&anchor| {
                    crate::monitor::subagents::report_anchor_near_last(anchor, time_updated)
                });

    Some(Session {
        id: session_id.to_string(),
        agent_type: AgentType::OpenCode,
        project_name,
        project_path: directory.to_string(),
        git_branch: None,
        github_url: None,
        status,
        last_message: display_message,
        last_message_role: last_role,
        last_message_subagent_report,
        flap_from_subagent_activity: false,
        last_activity_at,
        pid: process.pid,
        cpu_usage: process.cpu_usage,
        active_subagent_count: 0,
        form: process.form,
        jump_supported: jump_supported_for(process.form),
        unread: false, // 扫描出的活跃卡默认非未读；未读卡由 adapter 层合并
        turn_termination,
        unread_turned_green_at_ms: None,
        dsh_instance_id: None,
        dsh_subagent: None,
        title: Some(title),
    })
}

/// 获取最后一条消息的时间戳（毫秒）
fn get_last_message_time(conn: &Connection, session_id: &str) -> i64 {
    conn.query_row(
        "SELECT time_created FROM message WHERE session_id = ? ORDER BY time_created DESC, id DESC LIMIT 1",
        [session_id],
        |row| row.get::<_, i64>(0),
    )
    .unwrap_or(0)
}

/// 获取会话最后一条消息的角色、文本与失败错误摘要（错误供 §4.3 前置规则）
fn get_last_message_info(
    conn: &Connection,
    session_id: &str,
) -> (Option<String>, Option<String>, Option<LastError>) {
    // 查最后一条消息（id 为 ULID，作同毫秒平局破缺键）
    let mut stmt = match conn.prepare(
        "SELECT id, data FROM message WHERE session_id = ? ORDER BY time_created DESC, id DESC LIMIT 1",
    ) {
        Ok(s) => s,
        Err(_) => return (None, None, None),
    };

    let result = stmt.query_row([session_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    });

    let (message_id, data_json) = match result {
        Ok(r) => r,
        Err(_) => return (None, None, None),
    };

    // 解析 message.data JSON 获取 role 与 error 摘要
    let data = serde_json::from_str::<MessageData>(&data_json).ok();
    let role = data.as_ref().and_then(|d| d.role.clone());
    let error = data.and_then(|d| d.error).map(|e| LastError {
        name: e.name.unwrap_or_default(),
        message: e.data.and_then(|inner| inner.message),
    });

    // 查该消息的 text 类型 parts
    let text = get_message_text(conn, &message_id);

    (role, text, error)
}

/// 获取消息的文本内容（优先 text 类型，其次 reasoning）
fn get_message_text(conn: &Connection, message_id: &str) -> Option<String> {
    let mut stmt = conn
        .prepare("SELECT data FROM part WHERE message_id = ? ORDER BY time_created ASC, id ASC")
        .ok()?;

    let mut text_content: Option<String> = None;
    let mut reasoning_content: Option<String> = None;

    let rows = stmt.query_map([message_id], |row| row.get::<_, String>(0));
    if let Ok(rows) = rows {
        for row in rows.flatten() {
            if let Ok(part) = serde_json::from_str::<PartData>(&row) {
                match part.part_type.as_deref() {
                    Some("text") if text_content.is_none() => {
                        text_content = part.text;
                    }
                    Some("reasoning") if reasoning_content.is_none() => {
                        reasoning_content = part.text;
                    }
                    _ => {}
                }
            }
        }
    }

    let content = text_content.or(reasoning_content)?;
    truncate_display_text(&content)
}

/// 会话末条部件（跨消息，按落盘时间倒序取 1）+ 所属消息 role（spec §4.3）。
/// part 表自带 session_id 列，无需绕消息表过滤；role 经 LEFT JOIN message 取
struct SessionTailPart {
    message_id: String,
    message_role: Option<String>,
    part: serde_json::Value,
}

fn get_session_tail_part(conn: &Connection, session_id: &str) -> Option<SessionTailPart> {
    let row = conn
        .query_row(
            "SELECT p.message_id, p.data, m.data FROM part p \
             LEFT JOIN message m ON m.id = p.message_id \
             WHERE p.session_id = ?1 ORDER BY p.time_created DESC, p.id DESC LIMIT 1",
            [session_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .ok()?;
    let (message_id, part_data, message_data) = row;
    let part = serde_json::from_str(&part_data).ok()?;
    let message_role = message_data.and_then(|d| {
        serde_json::from_str::<MessageData>(&d)
            .ok()
            .and_then(|m| m.role)
    });
    Some(SessionTailPart {
        message_id,
        message_role,
        part,
    })
}

// ============================================================================
// 2.x（session_v2 / session_message）读路径——D0 定案 §D0-1/§D0-2
//
// 2.x 把 part 概念内联进 `session_message.data.content[]`，且新增消息级
// `data.finish` 宣告回合终态（v2 全库零 step 部件，见 D0-1）。下列函数与 1.x
// 并行存在：`Schema::detect` 分派后各走一路，1.x 路径零改动（零回归）。
// ============================================================================

/// 末条消息的角色、文本与失败错误摘要（2.x 版）。
/// 角色由 `session_message.type` 列给出（1.x 是 `message.data.role`）；
/// 文本取 `data.content[]` 内联内容；错误取 `data.error`（键名 `type`）。
fn get_last_message_info_v2(
    conn: &Connection,
    session_id: &str,
    error_lookback: bool,
) -> (Option<String>, Option<String>, Option<LastError>) {
    let Ok(mut stmt) = conn.prepare(
        "SELECT type, data FROM session_message WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
    ) else {
        return (None, None, None);
    };
    let Ok((_, data_json)) = stmt.query_row([session_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return (None, None, None);
    };
    let data = serde_json::from_str::<V2MessageData>(&data_json).ok();
    let parse_err = |d: &V2MessageData| {
        d.error.as_ref().map(|e| LastError {
            // 2.x 错误类型键名为 `type`（1.x 是 `name`）——对齐 1.x 的 name 语义，
            // `aborted` 对应 1.x 的 MessageAbortedError（D0-2 实证 11 条）
            name: e.error_type.clone().unwrap_or_default(),
            message: e.message.clone(),
        })
    };
    let mut error = data.as_ref().and_then(parse_err);
    if error.is_none() && error_lookback {
        // 评审二轮必办项 A（2026-10-03）：失败 idle 收尾时，错误证据可能挂在其前
        // 一条 assistant（1.x 形态）——回看最近 assistant 的 error。仅 TurnFailed
        // 场景置位（调用方按尾信号分派），既有形态（assistant 真尾 / 成功 idle）
        // 零影响
        if let Ok(assistant_json) = conn.query_row(
            "SELECT data FROM session_message WHERE session_id = ?1 AND type = 'assistant' ORDER BY seq DESC LIMIT 1",
            [session_id],
            |r| r.get::<_, String>(0),
        ) {
            error = serde_json::from_str::<V2MessageData>(&assistant_json)
                .ok()
                .as_ref()
                .and_then(parse_err);
        }
    }
    // role 与文本都取**最近的 user/assistant 消息**，不取真末条：
    // - 文本：2.x 回合收尾追加 `idle` 消息（无 content），取真末条会退化成标题；
    // - role：真末条在完工后是 `idle` ≠ "assistant"，会击穿 determine_opencode_status
    //   的 CPU 噪声护栏（`cpu>15 && last_role!=assistant`，2026-09-17 为完工后
    //   GC/索引后台尖峰绿黄横跳所设）——v1 完工末条 role=assistant 受保护，v2
    //   必须取最近对话消息的 role 才等价（评审 I3）。
    // error 仍取真末条（状态判定的前置规则要看末条错误）+ TurnFailed 时的
    // assistant 回看（见上）。
    let (role, text) = get_v2_last_conversation_text(conn, session_id);
    (role, text, error)
}

/// 最近的 user/assistant 消息的（角色, 展示文本）（跳过 2.x 特有的
/// idle/system/synthetic）。理由见 [`get_last_message_info_v2`]：回合收尾的
/// idle 消息既无 content 也不该作 role——role 与文本同源取最近对话消息。
fn get_v2_last_conversation_text(
    conn: &Connection,
    session_id: &str,
) -> (Option<String>, Option<String>) {
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, type, data FROM session_message WHERE session_id = ?1 AND type IN ('user','assistant')
         ORDER BY seq DESC LIMIT 1",
    ) else {
        return (None, None);
    };
    let Ok((message_id, mtype, data_json)) = stmt.query_row([session_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    }) else {
        return (None, None);
    };
    let data = serde_json::from_str::<V2MessageData>(&data_json).ok();
    // user 消息文本在 data.text 顶层（无 content[]）——评审 I2：漏此分支时 user 尾
    // （「输入刚提交」/悬垂提交）卡片消息行退化为标题。与 content.rs v2 reader
    // 的 user 分支同口径；assistant 仍走 content[] 提取，内联为空且存在
    // session_part 表（OpenCode v2.6.6）时回退读取拆分表。
    let text = data.as_ref().and_then(|d| {
        let inline = match &d.text {
            Some(t) if !t.is_empty() => truncate_display_text(t),
            _ => v2_message_text(&d.content),
        };
        if inline.is_some() || mtype != "assistant" || !has_session_part_table(conn) {
            return inline;
        }
        v2_session_part_text(conn, &message_id)
    });
    (Some(mtype), text)
}

/// 从 OpenCode v2.6.6 `session_part` 表提取 assistant 展示文本（按 ordinal 升序），
/// 归一化后复用 `v2_message_text`（优先首个非空 text，其次首个非空 reasoning）。
fn v2_session_part_text(conn: &Connection, message_id: &str) -> Option<String> {
    let mut stmt = conn
        .prepare("SELECT type, data FROM session_part WHERE message_id = ?1 ORDER BY ordinal ASC")
        .ok()?;
    let rows = stmt
        .query_map([message_id], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?))
        })
        .ok()?;
    let mut parts = Vec::new();
    for (ptype, data_json) in rows.flatten() {
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&data_json) else {
            continue;
        };
        let Some(obj) = value.as_object_mut() else {
            continue;
        };
        if obj.get("type").is_none_or(serde_json::Value::is_null) {
            if let Some(t) = ptype.filter(|s| !s.is_empty()) {
                obj.insert("type".to_string(), serde_json::Value::String(t));
            }
        }
        if obj
            .get("text")
            .and_then(|t| t.as_str())
            .is_some_and(|t| t.trim().is_empty())
        {
            continue;
        }
        parts.push(value);
    }
    v2_message_text(&parts)
}

/// 从 2.x `content[]` 提取展示文本：优先首个 text 元素，其次 reasoning；
/// 沿 1.x `get_message_text` 的系统提示跳过与 100 字符截断口径
fn v2_message_text(content: &[serde_json::Value]) -> Option<String> {
    let mut text_content: Option<String> = None;
    let mut reasoning_content: Option<String> = None;
    for c in content {
        let Some(t) = c.get("text").and_then(|x| x.as_str()) else {
            continue;
        };
        match c.get("type").and_then(|x| x.as_str()) {
            Some("text") if text_content.is_none() => text_content = Some(t.to_string()),
            Some("reasoning") if reasoning_content.is_none() => {
                reasoning_content = Some(t.to_string())
            }
            _ => {}
        }
    }
    let content = text_content.or(reasoning_content)?;
    truncate_display_text(&content)
}

/// 展示文本归一化（1.x/2.x 共用）：跳过系统提示 XML、按字符截断 100
fn truncate_display_text(content: &str) -> Option<String> {
    let trimmed = content.trim();
    if trimmed.starts_with('<') && (trimmed.contains("ultrawork") || trimmed.contains("mode>")) {
        return None;
    }
    if content.chars().count() > 100 {
        Some(format!(
            "{}...",
            content.chars().take(100).collect::<String>()
        ))
    } else {
        Some(content.to_string())
    }
}

/// 会话末条消息（2.x）+ `data.finish` / `data.outcome`——尾部信号的全部输入。
/// 2.x 无 part 表、无跨表 JOIN：一条 SQL 取末条即得 type/seq/data。
struct SessionTailV2 {
    message_type: String,
    finish: Option<String>,
    /// idle 消息的收尾结果（`{"outcome":"succeeded"}` 等，D0-2 定案判据输入）：
    /// 非 succeeded 的 idle 尾**不是完成**——不得给绿
    outcome: Option<String>,
    /// 末条 content 元素（待决 question 判据在此元素上跑，与 1.x 同一纯函数）
    tail_content: Option<serde_json::Value>,
}

fn get_session_tail_v2(conn: &Connection, session_id: &str) -> Option<SessionTailV2> {
    let row = conn
        .query_row(
            "SELECT type, data FROM session_message WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
            [session_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .ok()?;
    let (message_type, data_json) = row;
    let data: serde_json::Value = serde_json::from_str(&data_json).ok()?;
    let tail_content = data
        .get("content")
        .and_then(|c| c.as_array())
        .and_then(|a| a.last())
        .cloned();
    Some(SessionTailV2 {
        message_type,
        finish: data
            .get("finish")
            .and_then(|f| f.as_str())
            .map(String::from),
        outcome: data
            .get("outcome")
            .and_then(|o| o.as_str())
            .map(String::from),
        tail_content,
    })
}

/// 会话末条消息的时间戳（2.x，毫秒）——按 seq 倒序取（v2 无 id 平局键，seq 单调）
fn get_last_message_time_v2(conn: &Connection, session_id: &str) -> i64 {
    conn.query_row(
        "SELECT time_created FROM session_message WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
        [session_id],
        |row| row.get::<_, i64>(0),
    )
    .unwrap_or(0)
}

/// v2 尾部信号（D0-1 映射表）：
/// - 末条消息 `type == "idle"` 且 `data.outcome == "succeeded"`
///   （`{"outcome":"succeeded"}`）→ TurnDone（回合已收尾）。**D0-2 定案判据**
///   （评审 P1-4 + 二轮必办项 A，2026-10-03）：`outcome==succeeded` 才绿；
///   `outcome` 在场且 ≠ succeeded → **TurnFailed**（determine 层直接红——有
///   error 证据的场景已被 failed_request_status 前置规则正确着色，落到这里的是
///   无证据残余面，不落启发式假绿）；缺 `outcome` 证据 → Fallback 回退启发式
///   （2.0.22 实证 idle 恒带 outcome，缺失=形态漂移信号，保守但不猜）
/// - 末条 content 元素为**待决 question 工具**（丁T1，名字/形态判据同 1.x，
///   2.x 工具名键为 `name`）→ WaitingForUser
/// - 末条 content 元素 `type ∈ {reasoning, tool}` 或末条消息 `type == "user"`
///   → Running（进行中 / 输入刚提交）
/// - 末条 content 为 `text` ∧ 消息 `finish == "stop"` → TurnDone
/// - 其余（`finish == "tool-calls"`、system/synthetic 尾等）→ Fallback 启发式
fn tail_signal_v2(tail: &SessionTailV2) -> TailSignal {
    match tail.message_type.as_str() {
        "user" => return TailSignal::Running,
        "idle" if tail.outcome.as_deref() == Some("succeeded") => return TailSignal::TurnDone,
        "idle" if tail.outcome.is_some() => return TailSignal::TurnFailed,
        "idle" => return TailSignal::Fallback,
        _ => {}
    }
    let Some(c) = tail.tail_content.as_ref() else {
        // 无 content（system/synthetic 之类）→ 启发式
        return TailSignal::Fallback;
    };
    if pending_question_part(c) {
        return TailSignal::WaitingForUser;
    }
    match c.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
        "reasoning" | "tool" => TailSignal::Running,
        "text" => {
            if tail.finish.as_deref() == Some("stop") {
                TailSignal::TurnDone
            } else {
                // 无 finish（少数 22 条）或 finish=tool-calls → 尚有后续动作
                TailSignal::Running
            }
        }
        _ => TailSignal::Fallback,
    }
}

/// 消息是否含 step 部件（新格式标识；仅尾部为 text/patch 时按需调用）。
/// 沿模块既有模式取原始 data 在 Rust 侧解析（不依赖 SQLite JSON1 扩展）
fn message_has_step_part(conn: &Connection, message_id: &str) -> bool {
    let Ok(mut stmt) = conn.prepare("SELECT data FROM part WHERE message_id = ?1") else {
        return false;
    };
    let Ok(rows) = stmt.query_map([message_id], |r| r.get::<_, String>(0)) else {
        return false;
    };
    for row in rows.flatten() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&row) else {
            continue;
        };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("step-start") | Some("step-finish") => return true,
            _ => {}
        }
    }
    false
}

/// 会话尾部部件信号（spec 假绿治理 §4.3，2026-09-16）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TailSignal {
    /// step-finish(reason=stop)：回合结束 → 走既有 last_role+60s 启发式
    ///（60s 窗内 Waiting 红 → Idle 绿；用户验证该收尾转换为正常语义，保留）
    TurnDone,
    /// **2.x idle 非成功收尾**（`outcome` 在场且 ≠ succeeded，评审二轮必办项 A，
    /// 2026-10-03）→ Waiting 红。分工边界：error 证据（末条 assistant 的
    /// `data.error`）由 build_session_from_row 的 `failed_request_status` **前置
    /// 规则**先消费（aborted→绿 / provider.error→红）——能走到本信号的失败收尾
    /// 都是「无 error 证据」的残余面，直接红不落启发式（假绿治理：非成功回合
    /// 显示为完成正是要防的现象）。值域备注：2.0.22 实证只见过 succeeded，其余
    /// 值（failed/…）未观测——红是保守方向（需用户过目），观测到实值后按证据校准
    TurnFailed,
    /// 步骤进行中 / 用户输入刚提交 / step-finish(reason≠stop) → Processing 黄
    Running,
    /// **用户输入类工具待决**（丁T1，2026-09-21）→ Waiting 红：终端正显示问答 UI
    /// 等用户作答。判据见 [`pending_question_part`]（状态 pending/running 且无
    /// answers）——**语义红**（有明确证据），与「启发式假红」完全不同轴
    WaitingForUser,
    /// 无部件或老格式无 step 信号（team-mode text/patch）→ 回退既有启发式
    Fallback,
}

/// opencode 的用户输入类工具名（丁T1）：调用产物就是用户输入。
/// 来源 = 2026-09-21 本机 `~/.local/share/opencode/opencode.db` part 表全表扫描
/// （808 条 tool part）：`tool` 取值里 `question` 13 次，是唯一的问答工具；其余
/// bash/read/edit/write/glob/grep/skill/task/todowrite 均无 questions 入参形态。
/// **新增名字必须带实测证据**。
///
/// **形态加强面（复评 F-4 后收窄到 T3 同口径）**：名字外，`state.input` 满足
/// 「`questions[]` 非空 + 元素含 question + options[] 非空 + 每项含 label」
/// （= `inject::question::parse_questions` 的结构要求）也接住。
/// **实测发现（复核口径：全库 part 表逐行扫 `type=="tool"` 计数）**：13 条 question
/// part 里 12 条合 T3 口径，**1 条不合**——它用 `multiple` 键代替 `options`
/// （`{"questions":[{"header":"处理方式","multiple":[…],"question":"如何处理…"}]}`），
/// T3 的 `parse_questions` 会拒绝它（端点据此不出卡）。收窄前该条只靠名字命中；
/// 收窄后形态分支同样不接（两处口径一致，不会出现「状态链说问答、端点说不出卡」的
/// 自相矛盾）。名字分支仍兜住它（名字是权威判据，见上）。
const USER_INPUT_TOOL_NAME: &str = "question";

/// `state.input` 是否满足 T3 问答形态（`inject::question::parse_questions` 的
/// 结构要求；此处手写同口径，理由同 codex 侧——monitor 不向 inject 倒挂）
fn input_has_questions_shape(state: &serde_json::Value) -> bool {
    let Some(arr) = state.pointer("/input/questions").and_then(|q| q.as_array()) else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    arr.iter().all(|q| {
        q.get("question").and_then(|x| x.as_str()).is_some()
            && q.get("options")
                .and_then(|o| o.as_array())
                .map(|opts| {
                    !opts.is_empty()
                        && opts
                            .iter()
                            .all(|o| o.get("label").and_then(|l| l.as_str()).is_some())
                })
                .unwrap_or(false)
    })
}

/// 待决 question part 判定（丁T1，纯函数，可测）：
/// 尾部 part 是 question 工具的调用且**尚未作答** → true。
///
/// 判据三层（全部来自 2026-09-21 本机 part 表实证，13 条 question part 全表）：
/// 1. **是不是 question**：`type=="tool"` 且（`tool=="question"` ∨ `state.input`
///    满足 T3 问答形态——见 [`input_has_questions_shape`]）——名字是权威、形态是
///    加强面（工具改名也接住），与 codex 侧同款口径；
/// 2. **在不在等**：`state.status` ∈ {`pending`, `running`}——事件日志实证
///    pending 13 次 / running 13 次（同一调用的两次事件）；`completed` 与 `error`
///    分别是已答与被拒/中断，**不触发**；
/// 3. **有没有答过**：`state.metadata` 无 `answers` 键——completed 的 metadata
///    实证形态 `{"answers":[["out"]],"truncated":false}`，pending/running 无 metadata。
///    第三层与第二层冗余是有意的：未来若某版本在 pending 期间预写 metadata，
///    有 answers 即视为已答（宁漏不误报）。
///
/// **判据在待决窗口可达的机理（复评 M-2 补充证据；数字由本实现独立复跑，
/// 复核口径：part 表逐行取 question part 的 `time_created` 与 `state.time.start` /
/// `state.time.end` / 所属 `session.time_updated` 三差）**：
/// 13 条 question part 全表，`state.time.start - part.time_created` ∈
/// **[5ms, 3970ms]**（多数 < 3s）——**part 行在工具启动时就落盘**；
/// 而 `state.time.end - part.time_created` ∈ **[4.0s, 1900s]**（≈32 分钟），
/// `session.time_updated - part.time_created` ∈ **[-4.2s, 875s]**——终态时刻远在其后。
/// 即待决窗口内该行**存在且状态非终态**（pending/running），判据可达；
/// 「只见过 completed/error」是**终态快照**的观感，不是行生命周期的事实。
/// 待决窗口的实机确认由 `#[ignore]` 用例 `opencode_question_live_pending_and_answered`
/// 承担（常规门禁只编译不跑）。
///
/// **`pending` 拍 payload 未就绪（复审 F2-3 入档）**：实测 `pending` 事件里
/// `state.input` 恒为 `{}`（questions 尚未写入），要到 `running` 拍才有；空窗
/// **5ms–4s**（与上面的 `time.start - time_created` 区间同源）。对本函数无影响——
/// **名字分支是这一拍的唯一判据**（`tool == "question"`，不依赖 input），待决红灯
/// 照常成立。受影响的是**卡片**：端点拿不到 questions → `available=false` → 卡自隐
/// 一拍，等下一次状态跃迁重拉补上（前端已知限制见 `src/mobile/QuestionCard.tsx`
/// 文件头「已知限制之二」）。
/// 供内容层原生待答核验复用（单一判据源，避免两处漂移）。
pub(crate) fn pending_question_part_pub(part: &serde_json::Value) -> bool {
    pending_question_part(part)
}

fn pending_question_part(part: &serde_json::Value) -> bool {
    if part.get("type").and_then(|t| t.as_str()) != Some("tool") {
        return false;
    }
    let state = part.get("state").unwrap_or(&serde_json::Value::Null);
    // 工具名双键（适配批评审 I1）：v1 part 的键是 `tool`，v2 content 元素的键是
    // `name`（D0-1 定案）——单查 `tool` 在 v2 下恒 false，名字分支（pending 拍
    // input={} 时的唯一判据，F2-3）整体失效。双键对 v1 语义无害叠加。
    let tool_name = part
        .get("name")
        .and_then(|t| t.as_str())
        .or_else(|| part.get("tool").and_then(|t| t.as_str()));
    let by_name = tool_name == Some(USER_INPUT_TOOL_NAME);
    let by_shape = input_has_questions_shape(state);
    if !(by_name || by_shape) {
        return false;
    }
    if !matches!(
        state.get("status").and_then(|s| s.as_str()),
        Some("pending") | Some("running")
    ) {
        return false;
    }
    // 已答（metadata.answers 在场）→ 不触发；metadata 缺失/null 视为未答
    let answered = state
        .get("metadata")
        .and_then(|m| m.get("answers"))
        .is_some_and(|a| !a.is_null());
    !answered
}

/// 尾部部件 → 信号（纯函数）。词汇表活体取证 2026-09-16（opencode v1.18.22）：
/// step-start / reasoning / tool / step-finish(reason=tool-calls|stop)。
/// 注意 reason=length 归 Running（宁黄不假绿），与 ZCode part_entry_kind 的
/// length→TurnEnd 语义相反，故不共享其映射（spec §8 决策 7）。
///
/// 丁T1 插入点：待决 question part → [`TailSignal::WaitingForUser`]（红灯）；
/// **其余 tool 部件语义零变化**（仍 Running 黄）——顺序放在下方 `"step-start" |
/// "reasoning" | "tool"` 臂**之前**，因为 question 也走 `"tool"` 臂
fn tail_part_signal(
    part: &serde_json::Value,
    message_role: Option<&str>,
    message_has_step: bool,
) -> TailSignal {
    // 用户消息的部件（任意类型）= 输入刚提交——含 assistant 占位行空窗
    //（opencode 按回车后 ~130ms 即写空 assistant 行，末条 part 仍属 user 消息）
    if message_role == Some("user") {
        return TailSignal::Running;
    }
    // 丁T1：待决的用户输入类工具调用（question UI 开着，等用户作答）→ 语义红。
    // 已答 / 被拒（error）的 question part 落回下方既有臂（tool → Running 黄），
    // 与「红=失败/批准专用」的既有裁决不冲突：那条针对**启发式**假红（正常完成
    // 不走红），本条是**证据红**（用户确实被问住了）
    if pending_question_part(part) {
        return TailSignal::WaitingForUser;
    }
    let ptype = part
        .get("type")
        .and_then(|t| t.as_str())
        .unwrap_or_default();
    match ptype {
        "step-finish" => {
            if part.get("reason").and_then(|r| r.as_str()) == Some("stop") {
                TailSignal::TurnDone
            } else {
                TailSignal::Running // tool-calls / length 等：后续还有动作
            }
        }
        "step-start" | "reasoning" | "tool" => TailSignal::Running,
        // assistant 的 text/patch：消息含 step 部件 → 新格式流式窗口进行中；
        // 无 step 部件 → team-mode 老格式无信号，回退启发式（老会话零回归）
        "text" | "patch" => {
            if message_has_step {
                TailSignal::Running
            } else {
                TailSignal::Fallback
            }
        }
        _ => TailSignal::Fallback,
    }
}

/// 该错误名是否代表「用户主动中止」——跨 schema 双形态（D0-2 实证）：
/// 1.x `data.error.name == "MessageAbortedError"`；2.x `data.error.type == "aborted"`
/// （本机 11 条实测，形如 `{"type":"aborted","message":"Aborted"}`）
fn is_abort_error(name: &str) -> bool {
    name == "MessageAbortedError" || name == "aborted"
}

/// 末条消息失败判定（spec §4.3 前置规则，2026-09-17 用户裁决）：末条消息
/// `data.error` 非空 → Some(终态)，优先于尾部部件信号——失败请求的 error 落在
/// 0 part 的空 assistant 占位行上、尾部 part 停留在 user 文本，走部件规则会
/// 误判「输入刚提交」永久黄。用户主动中止（1.x `MessageAbortedError` /
/// 2.x `aborted`，见 [`is_abort_error`]）→ Idle 绿（主动终止是用户已知事实，
/// 不提示）；其余 error（含 name 缺失）→ Waiting 红（需要介入，绿→红边沿为正确报警）
fn failed_request_status(error_name: Option<&str>) -> Option<SessionStatus> {
    match error_name {
        None => None,
        Some(n) if is_abort_error(n) => Some(SessionStatus::Idle),
        Some(_) => Some(SessionStatus::Waiting),
    }
}

/// OpenCode 状态判断：tail=Running（会话尾部部件强信号——步骤进行中/用户输入/
/// step-finish(reason≠stop)）→ 直接 Processing；tail=WaitingForUser（丁T1：待决
/// question 部件）→ 直接 Waiting；否则——非 assistant 回复完且 CPU > 15% →
/// Processing，user 尾近期活跃 → Processing，其余（含 assistant 回复完）→ Idle
/// 完成即绿（2026-09-17 用户裁决：红=失败/批准专用，失败红由
/// failed_request_status 前置规则给出，本函数不再产出**启发式** Waiting）。
///
/// **丁T1 与该裁决的关系（写清防误读）**：那条裁决否定的是「正常完成/停更猜等待」
/// 这类**启发式**假红（旧实现 60s 窗内判 Waiting，用户验证是噪声）；本次新增的
/// Waiting 是**语义红**——尾部存在待决的 question 部件（用户输入类工具调用没被
/// 回答，问答 UI 就开在终端上），有明确证据，与「运行中不误红灯」不矛盾：
/// 已答（metadata.answers）/ 被拒（state.status=error）的 question 都在
/// [`pending_question_part`] 处被排除，落回既有语义
fn determine_opencode_status(
    cpu: f32,
    last_role: Option<&str>,
    last_msg_time: i64,
    session_updated: i64,
    tail: TailSignal,
) -> SessionStatus {
    // 尾部部件强信号（spec 假绿治理 §4.3）：步骤进行中/用户输入 → 黄灯，短路既有
    // 启发式（修「输入瞬间绿→红假语音」「运行全程红」「单步>60s 假绿」三症状）
    if tail == TailSignal::Running {
        return SessionStatus::Processing;
    }
    // 丁T1：待决问答 = 语义红（终端在等用户作答）——短路既有启发式（否则 60s 后
    // 落 Idle 绿、问答卡挂不上去）
    if tail == TailSignal::WaitingForUser {
        return SessionStatus::Waiting;
    }
    // 2.x idle 非成功收尾（评审二轮必办项 A）：语义红，不落启发式——能走到这里的
    // 是「无 error 证据」的残余面（有证据已被 failed_request_status 前置规则
    // 着色：aborted→绿 / provider.error→红），非成功回合显示为完成正是假绿治理
    // 要防的现象。近期/过期都红（失败不随时间转绿）
    if tail == TailSignal::TurnFailed {
        return SessionStatus::Waiting;
    }
    // CPU 为瞬时采样噪声大：仅当会话不是"assistant 已回复完"且 CPU 明显高（阈值提高至 15%）
    // 才升级为 Processing，避免任务结束后后台活动（GC/索引）导致绿黄横跳
    if cpu > 15.0 && last_role != Some("assistant") {
        SessionStatus::Processing
    } else {
        // 检查是否近期活跃（最后消息时间或会话更新时间在 60s 内）
        let now = chrono::Utc::now().timestamp_millis();
        let last_active = last_msg_time.max(session_updated);
        let is_recent =
            now - last_active < crate::monitor::app_status::CONTENT_FRESH_OPENCODE_MS as i64;
        // user 尾 + 近期活跃 = 输入刚提交 → 黄；其余（含 assistant 回复完）→ Idle
        // 完成即绿（2026-09-17 用户裁决）：不再有 60s Waiting 红窗
        if last_role == Some("user") && is_recent {
            SessionStatus::Processing
        } else {
            SessionStatus::Idle
        }
    }
}

/// 毫秒时间戳 → ISO 8601 字符串
fn ms_to_iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp(ms / 1000, 0)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_else(|| "Unknown".to_string())
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn cpu_spike_after_assistant_reply_is_not_processing() {
        // assistant 已回复完：CPU 抖动（后台 GC/索引）不得把状态拉回 Processing；
        // 完成即绿（2026-09-17 裁决）：新鲜窗口内高 CPU 也不回黄/红
        let now = chrono::Utc::now().timestamp_millis();
        assert_eq!(
            determine_opencode_status(50.0, Some("assistant"), now, now, TailSignal::Fallback),
            SessionStatus::Idle
        );
        let old = now - 61_000;
        assert_eq!(
            determine_opencode_status(50.0, Some("assistant"), old, old, TailSignal::Fallback),
            SessionStatus::Idle
        );
    }

    #[test]
    fn cpu_still_marks_processing_before_reply() {
        // 尚未回复完（最后消息是 user）：高 CPU 正常判 Processing
        let now = chrono::Utc::now().timestamp_millis();
        assert_eq!(
            determine_opencode_status(50.0, Some("user"), now, now, TailSignal::Fallback),
            SessionStatus::Processing
        );
    }
}

#[cfg(test)]
mod tail_signal_tests {
    use super::*;

    fn part(ptype: &str, reason: Option<&str>) -> serde_json::Value {
        let mut v = serde_json::json!({ "type": ptype });
        if let Some(r) = reason {
            v["reason"] = serde_json::json!(r);
        }
        v
    }

    /// §4.3 判定表（词汇表活体取证 2026-09-16，opencode v1.18.22）
    #[test]
    fn tail_part_signal_rules() {
        // step-finish(stop) → 回合结束信号（TurnDone → 完成即绿，2026-09-17 裁决）
        assert_eq!(
            tail_part_signal(&part("step-finish", Some("stop")), Some("assistant"), false),
            TailSignal::TurnDone
        );
        // step-finish(tool-calls / length) → 后续还有动作（length 宁黄不假绿，spec §8 决策 7）
        assert_eq!(
            tail_part_signal(
                &part("step-finish", Some("tool-calls")),
                Some("assistant"),
                false
            ),
            TailSignal::Running
        );
        assert_eq!(
            tail_part_signal(
                &part("step-finish", Some("length")),
                Some("assistant"),
                false
            ),
            TailSignal::Running
        );
        // 步骤进行中部件
        assert_eq!(
            tail_part_signal(&part("step-start", None), Some("assistant"), false),
            TailSignal::Running
        );
        assert_eq!(
            tail_part_signal(&part("reasoning", None), Some("assistant"), false),
            TailSignal::Running
        );
        assert_eq!(
            tail_part_signal(&part("tool", None), Some("assistant"), false),
            TailSignal::Running
        );
        // 用户消息的部件（任意类型）= 输入刚提交（含 assistant 占位行空窗）→ Running（修输入瞬间假红）
        assert_eq!(
            tail_part_signal(&part("text", None), Some("user"), false),
            TailSignal::Running
        );
        // assistant text/patch：新格式（消息含 step 部件）流式窗口 → Running；
        // 老格式 team-mode（无 step 部件）→ Fallback 回退启发式（老会话零回归）
        assert_eq!(
            tail_part_signal(&part("text", None), Some("assistant"), true),
            TailSignal::Running
        );
        assert_eq!(
            tail_part_signal(&part("text", None), Some("assistant"), false),
            TailSignal::Fallback
        );
        assert_eq!(
            tail_part_signal(&part("patch", None), Some("assistant"), false),
            TailSignal::Fallback
        );
        // 未知类型 / 无 role 信息 → Fallback
        assert_eq!(
            tail_part_signal(&part("file", None), Some("assistant"), false),
            TailSignal::Fallback
        );
        assert_eq!(
            tail_part_signal(&part("text", None), None, false),
            TailSignal::Fallback
        );
    }

    /// Running 强信号短路既有启发式：即便 last_role=assistant 且新鲜（旧逻辑判 Waiting 红），
    /// 也返回 Processing（修「输入瞬间绿→红假语音」与「运行全程红」）；
    /// 时间戳超窗（单步 >60s 无新消息，旧逻辑落 Idle 假绿）同样短路（症状③回归锁，spec §4.3）
    #[test]
    fn running_signal_short_circuits_to_processing() {
        let now = chrono::Utc::now().timestamp_millis();
        assert_eq!(
            determine_opencode_status(0.0, Some("assistant"), now, now, TailSignal::Running),
            crate::session::SessionStatus::Processing
        );
        let old = now - 61_000;
        assert_eq!(
            determine_opencode_status(0.0, Some("assistant"), old, old, TailSignal::Running),
            crate::session::SessionStatus::Processing
        );
    }

    /// 末条消息失败判定（§4.3 前置规则，2026-09-17 用户裁决）：
    /// APIError → 红（需介入）；主动中止（Esc）→ 绿（用户已知，不提示）；
    /// 无 error → None 走尾部部件规则；未知 error 一律红（宁红不漏报）
    #[test]
    fn failed_request_status_rules() {
        assert_eq!(
            failed_request_status(Some("APIError")),
            Some(crate::session::SessionStatus::Waiting)
        );
        assert_eq!(
            failed_request_status(Some("MessageAbortedError")),
            Some(crate::session::SessionStatus::Idle)
        );
        assert_eq!(
            failed_request_status(Some("WhateverError")),
            Some(crate::session::SessionStatus::Waiting)
        );
        assert_eq!(failed_request_status(None), None);
    }

    /// 尾部件查询平局破缺：同毫秒两条 part 按 id 倒序取——id 为 ULID（字典序=时间序，
    /// opencode 自身索引同以 id 为顺序键）；无破缺时平局胜者依查询计划而定，
    /// text 与 step-finish(stop) 信号互异（Running vs TurnDone）会翻转状态
    #[test]
    fn tail_part_tie_breaks_by_id_desc() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1','s1',100,'{\"role\":\"assistant\"}')",
            [],
        )
        .unwrap();
        // 同毫秒两条，插入序与 id 序相悖（先插 id 大者）：应稳定取 id 大的 step-finish(stop)
        conn.execute(
            "INSERT INTO part VALUES ('prt_0AA2','m1','s1',300,'{\"type\":\"step-finish\",\"reason\":\"stop\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('prt_0AA1','m1','s1',300,'{\"type\":\"text\",\"text\":\"hi\"}')",
            [],
        )
        .unwrap();
        let tail = get_session_tail_part(&conn, "s1").unwrap();
        assert_eq!(
            tail.part.get("type").and_then(|t| t.as_str()),
            Some("step-finish")
        );
    }

    /// TurnDone / Fallback：完成即绿（2026-09-17 用户裁决——正常完成不走红，
    /// 红=失败/批准专用；新鲜窗口内也不再 Waiting），超窗 Idle 不变
    #[test]
    fn turn_done_and_fallback_complete_green_immediately() {
        let now = chrono::Utc::now().timestamp_millis();
        for tail in [TailSignal::TurnDone, TailSignal::Fallback] {
            assert_eq!(
                determine_opencode_status(0.0, Some("assistant"), now, now, tail),
                crate::session::SessionStatus::Idle,
                "完成即绿：新鲜窗口内也不走红"
            );
            let old = now - 61_000;
            assert_eq!(
                determine_opencode_status(0.0, Some("assistant"), old, old, tail),
                crate::session::SessionStatus::Idle
            );
        }
    }

    // ==== 丁T1 · 待决 question 部件 → 语义红 ====

    /// 真实夹具（2026-09-21 本机 part 表实测形态）：question 工具调用，state.status
    /// ∈ {pending, running}（事件日志实证各 13 次），无 metadata。input.questions
    /// 为结构化题目数组
    fn question_part(status: &str, metadata: Option<serde_json::Value>) -> serde_json::Value {
        let mut state = serde_json::json!({
            "status": status,
            "input": {"questions": [{
                "question": "Which folder should hold build output?",
                "header": "Build output folder",
                "options": [
                    {"label": "dist", "description": "Place build output in the dist folder"},
                    {"label": "out", "description": "Place build output in the out folder"}
                ]
            }]}
        });
        if let Some(m) = metadata {
            state["metadata"] = m;
        }
        serde_json::json!({
            "type": "tool",
            "callID": "call_00_wYIBa5tx0EDcP9ttqb1W0316",
            "tool": "question",
            "state": state
        })
    }

    /// 待决主判据（丁T1）：pending / running 的 question part → WaitingForUser；
    /// 已答（completed + metadata.answers）与被拒（error）→ 不触发（落回既有语义）
    #[test]
    fn pending_question_part_detection() {
        let answered = serde_json::json!({"answers": [["out"]], "truncated": false});
        for status in ["pending", "running"] {
            assert!(
                pending_question_part(&question_part(status, None)),
                "{status} 的 question part 必须判待决"
            );
        }
        // 已答：completed + metadata.answers（真实形态，本机 9 次）
        assert!(
            !pending_question_part(&question_part("completed", Some(answered))),
            "有 answers → 不触发"
        );
        // 被拒 / 中断：error（本机 4 次，error 字段形如 "The user dismissed this question"）
        assert!(
            !pending_question_part(&question_part("error", None)),
            "error 状态落回既有语义（不抢 failed_request_status 的判定）"
        );
        // completed 但 metadata 缺失（防御）：仍视为已答（状态层排除）
        assert!(!pending_question_part(&question_part("completed", None)));
    }

    /// 非 question 的 tool 部件 → 不触发（零回归）：既有 tool 部件仍走 Running 黄
    #[test]
    fn non_question_tool_part_is_not_pending() {
        let bash_tool = serde_json::json!({
            "type": "tool",
            "tool": "bash",
            "state": {"status": "running", "input": {"command": "ls"}}
        });
        assert!(!pending_question_part(&bash_tool));
        assert_eq!(
            tail_part_signal(&bash_tool, Some("assistant"), false),
            TailSignal::Running,
            "普通工具调用尾部仍是运行中（零回归）"
        );
        // 非 tool 类型的 part 也不触发
        assert!(!pending_question_part(&serde_json::json!({"type": "text"})));
    }

    /// 形态加强面：工具改名但 `state.input.questions[]` 形态在场 → 同样接住
    ///（与 codex 侧同款口径；风险边界见 codex_parser::arguments_have_questions_shape）
    #[test]
    fn question_shape_with_other_tool_name_also_pending() {
        let renamed = question_part("running", None);
        let mut v = renamed.clone();
        v["tool"] = serde_json::json!("question_v2");
        assert!(
            pending_question_part(&v),
            "问答形态加强面：工具改名不影响接住"
        );
        // 形态不存在（无 questions / 空数组）→ 不触发
        let mut empty = renamed.clone();
        empty["state"]["input"] = serde_json::json!({"questions": []});
        empty["tool"] = serde_json::json!("other");
        assert!(!pending_question_part(&empty));
        let mut none = renamed;
        none["state"]["input"] = serde_json::json!({"command": "ls"});
        none["tool"] = serde_json::json!("other");
        assert!(!pending_question_part(&none));
    }

    /// 复评 F-4：形态分支收窄到 T3 口径（`questions[]` 非空 + 元素含 question +
    /// options[] 非空 + 每项含 label）。**本机实测真实反例**：有一条 question part 用
    /// `multiple` 键代替 `options`
    /// （`{"questions":[{"header":"处理方式","multiple":[…],"question":"如何处理…"}]}`，
    /// 2026-09-21 part 表全表 13 条中唯一不合 T3 口径者）——`parse_questions` 会拒绝它，
    /// 故形态分支也不得接（两处口径一致，防「状态链说问答、端点说不出卡」的自相矛盾）；
    /// 名字分支仍兜住它
    #[test]
    fn shape_branch_narrowed_to_t3_criterion() {
        let mut real_multiple = question_part("running", None);
        real_multiple["tool"] = serde_json::json!("question_renamed");
        real_multiple["state"]["input"] = serde_json::json!({
            "questions": [{
                "header": "处理方式",
                "multiple": [{"description": "重命名", "label": "隔离文件（推荐）"}],
                "question": "如何处理这个损坏的会话日志？"
            }]
        });
        assert!(
            !pending_question_part(&real_multiple),
            "用 multiple 键的真实反例：形态分支不接（与 parse_questions 口径一致）"
        );
        // 名字分支仍兜住（名字命中 → 不看形态）
        let mut by_name = real_multiple.clone();
        by_name["tool"] = serde_json::json!("question");
        assert!(
            pending_question_part(&by_name),
            "名字是权威判据：名字命中时不看形态"
        );
        // 元素级不合（缺 label / options 空 / 缺 question）→ 形态分支不接
        for bad_input in [
            serde_json::json!({"questions": [{"question": "q", "options": [{"description": "d"}]}]}),
            serde_json::json!({"questions": [{"question": "q", "options": []}]}),
            serde_json::json!({"questions": [{"options": [{"label": "a"}]}]}),
        ] {
            let mut v = question_part("running", None);
            v["tool"] = serde_json::json!("other");
            v["state"]["input"] = bad_input.clone();
            assert!(
                !pending_question_part(&v),
                "元素级不合 T3 口径 → 不接：{bad_input}"
            );
        }
        // 一致性抽查：形态判据与 T3 的 parse_questions 对同一输入同判
        for case in [
            real_multiple["state"]["input"].to_string(),
            serde_json::json!({"questions":[{"question":"q","options":[{"label":"a"}]}]})
                .to_string(),
        ] {
            assert_eq!(
                pending_question_part(
                    &serde_json::json!({"type":"tool","tool":"other_tool","state":{"status":"running","input":serde_json::from_str::<serde_json::Value>(&case).unwrap()}})
                ),
                crate::inject::question::parse_questions(&case).is_some(),
                "两处判据必须一致，输入：{case}"
            );
        }
    }

    /// 待决部件 → 尾部信号 WaitingForUser；已答/被拒 → 落回原有 Running 黄
    #[test]
    fn tail_part_signal_routes_pending_question_to_waiting() {
        assert_eq!(
            tail_part_signal(&question_part("running", None), Some("assistant"), false),
            TailSignal::WaitingForUser
        );
        let answered = serde_json::json!({"answers": [["out"]], "truncated": false});
        assert_eq!(
            tail_part_signal(
                &question_part("completed", Some(answered)),
                Some("assistant"),
                false
            ),
            TailSignal::Running,
            "已答的 question 是普通工具调用（黄，零回归）"
        );
        assert_eq!(
            tail_part_signal(&question_part("error", None), Some("assistant"), false),
            TailSignal::Running,
            "被拒/中断的 question 落回既有 tool 语义"
        );
    }

    /// WaitingForUser 短路启发式 → Waiting 红（与「完成即绿」裁决不冲突：
    /// 那条针对启发式假红，本条是证据红）
    #[test]
    fn waiting_for_user_signal_short_circuits_to_waiting() {
        let now = chrono::Utc::now().timestamp_millis();
        assert_eq!(
            determine_opencode_status(0.0, Some("assistant"), now, now, TailSignal::WaitingForUser),
            crate::session::SessionStatus::Waiting
        );
        // 超窗（1h 无新消息）同样红灯——问答 UI 开着与时间无关
        let old = now - 3_600_000;
        assert_eq!(
            determine_opencode_status(0.0, Some("assistant"), old, old, TailSignal::WaitingForUser),
            crate::session::SessionStatus::Waiting
        );
    }

    /// 既有短路序不打架（丁T1）：末条消息 `data.error`（failed_request_status）
    /// 优先于尾部部件信号——question 的 error 落在 **part 的 state**（非
    /// message.data.error），二者互不遮蔽。本测试锁住两条路径各自的结果
    #[test]
    fn failed_request_precedence_does_not_conflict_with_question_state_error() {
        // message.data.error 在场 → 前置规则胜（question 的 state.error 不在 message 上）
        assert_eq!(
            failed_request_status(Some("APIError")),
            Some(crate::session::SessionStatus::Waiting)
        );
        // question 的 state.error（被拒）不产 message error → 前置规则返回 None，
        // 状态由 tail signal 决定（被拒的 question 落 Running 黄）
        assert_eq!(failed_request_status(None), None);
        assert_eq!(
            tail_part_signal(&question_part("error", None), Some("assistant"), false),
            TailSignal::Running
        );
    }

    /// 尾部件查询：跨消息取会话末条 part + 所属 role（占位行空窗场景——末条 part 属 user 消息）
    #[test]
    fn session_tail_part_crosses_messages() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1','s1',100,'{\"role\":\"user\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m2','s1',200,'{\"role\":\"assistant\"}')",
            [],
        )
        .unwrap();
        // 占位行 m2 无部件；末条 part 属 m1（user）
        conn.execute(
            "INSERT INTO part VALUES ('prt_001','m1','s1',101,'{\"type\":\"text\",\"text\":\"列一下目录\"}')",
            [],
        )
        .unwrap();
        let tail = get_session_tail_part(&conn, "s1").unwrap();
        assert_eq!(tail.message_role.as_deref(), Some("user"));
        assert_eq!(tail.part.get("type").and_then(|t| t.as_str()), Some("text"));
        // m2 无 step 部件
        assert!(!message_has_step_part(&conn, "m2"));
        // step 部件探测
        conn.execute(
            "INSERT INTO part VALUES ('prt_002','m2','s1',300,'{\"type\":\"step-finish\",\"reason\":\"stop\"}')",
            [],
        )
        .unwrap();
        assert!(message_has_step_part(&conn, "m2"));
        // 末条 part 现属 m2 → role assistant
        let tail2 = get_session_tail_part(&conn, "s1").unwrap();
        assert_eq!(tail2.message_role.as_deref(), Some("assistant"));
    }
}

/// 2.x schema 分派与读路径测试（D1，夹具=本机真实库脱敏导出，D0-4 定案）
#[cfg(test)]
mod v2_tests {
    use super::*;
    use crate::session::ProcessForm;

    fn fake_process(pid: u32, cwd: &str) -> AgentProcess {
        AgentProcess {
            pid,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from(cwd)),
            form: ProcessForm::Cli,
            exe: None,
        }
    }

    /// 观察辅助：确认窗口 pid 打开着会话 sid（R1 观察驱动匹配的测试输入）
    fn opened(
        pid: u32,
        sid: &str,
    ) -> (
        u32,
        crate::monitor::opencode_observation::ResolvedObservation,
    ) {
        (
            pid,
            crate::monitor::opencode_observation::ResolvedObservation::Opened {
                session_id: sid.to_string(),
                directory: None,
            },
        )
    }

    /// 建 v2 库：session_v2 + session_message（+ project 供兜底段安静退场）
    fn v2_db(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT,
                 time_updated INTEGER, version TEXT, time_idle INTEGER, idle_outcome TEXT);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);
             CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT, name TEXT);",
        )
        .unwrap();
    }

    fn ins_session(conn: &Connection, id: &str, dir: &str, title: &str, ts: i64) {
        conn.execute(
            "INSERT INTO session_v2 (id, project_id, directory, title, time_updated, version)
             VALUES (?1,'p1',?2,?3,?4,'2.0.22')",
            rusqlite::params![id, dir, title, ts],
        )
        .unwrap();
    }

    fn ins_msg(conn: &Connection, id: &str, sid: &str, mtype: &str, seq: i64, ts: i64, data: &str) {
        conn.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES (?1,?2,?3,?4,?5,?5,?6)",
            rusqlite::params![id, sid, mtype, seq, ts, data],
        )
        .unwrap();
    }

    /// 夹具形态取自本机真实库脱敏导出（out/v2-messages.json）：
    /// assistant 消息 data 顶层含 time/agent/model/content/finish/cost/tokens
    fn assistant_data(content: &str, finish: Option<&str>) -> String {
        match finish {
            Some(f) => format!(
                r#"{{"time":{{"created":1}},"agent":"build","content":{content},"finish":"{f}"}}"#
            ),
            None => format!(r#"{{"time":{{"created":1}},"agent":"build","content":{content}}}"#),
        }
    }

    /// schema 探测：v2 库 → is_v2；纯 v1 库 → 非 v2（分派判据）
    #[test]
    fn schema_detect_by_table_presence() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("v2.db");
        v2_db(&p);
        let c = Connection::open(&p).unwrap();
        assert!(Schema::detect(&c).is_v2);
        assert_eq!(Schema::detect(&c).session_table(), "session_v2");

        let p1 = tmp.path().join("v1.db");
        let c1 = Connection::open(&p1).unwrap();
        c1.execute_batch("CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT);")
            .unwrap();
        assert!(!Schema::detect(&c1).is_v2);
        assert_eq!(Schema::detect(&c1).session_table(), "session");
    }

    /// v2 消息读取：type 列给角色、content[] 内联给文本（无需 part 表）
    #[test]
    fn v2_message_info_reads_type_and_inline_content() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        ins_msg(
            &conn,
            "m1",
            "s1",
            "user",
            1,
            100,
            r#"{"time":{"created":100},"text":"hi","files":[],"agents":[]}"#,
        );
        ins_msg(
            &conn,
            "m2",
            "s1",
            "assistant",
            2,
            200,
            &assistant_data(r#"[{"type":"text","text":"Hello there"}]"#, Some("stop")),
        );
        let (role, text, err) = get_last_message_info_v2(&conn, "s1", false);
        assert_eq!(role.as_deref(), Some("assistant"));
        assert_eq!(text.as_deref(), Some("Hello there"));
        assert!(err.is_none());
        assert_eq!(get_last_message_time_v2(&conn, "s1"), 200);
    }

    /// v2 错误形态：`data.error.{type,message}`（1.x 是 `{name,data.message}`）
    #[test]
    fn v2_error_uses_type_key() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        ins_msg(
            &conn,
            "m1",
            "s1",
            "assistant",
            1,
            100,
            r#"{"time":{"created":100},"content":[],"error":{"type":"aborted","message":"Aborted"}}"#,
        );
        let (_, _, err) = get_last_message_info_v2(&conn, "s1", false);
        let e = err.expect("错误须解析");
        assert_eq!(e.name, "aborted");
        assert_eq!(e.message.as_deref(), Some("Aborted"));
        // aborted → Idle 绿（沿 1.x MessageAbortedError 语义，D0-2）
        assert_eq!(
            failed_request_status(Some(&e.name)),
            Some(crate::session::SessionStatus::Idle)
        );
        // provider.error → Waiting 红
        assert_eq!(
            failed_request_status(Some("provider.error")),
            Some(crate::session::SessionStatus::Waiting)
        );
    }

    /// v2 尾部信号映射（D0-1 表）逐臂
    #[test]
    fn v2_tail_signal_mapping() {
        let mk = |mtype: &str, content: Option<&str>, finish: Option<&str>| SessionTailV2 {
            message_type: mtype.to_string(),
            finish: finish.map(String::from),
            outcome: None,
            tail_content: content.map(|c| serde_json::from_str(c).unwrap()),
        };
        // 末条 idle 消息 ∧ outcome=succeeded → TurnDone（2.0.22 实证 10 条）
        assert_eq!(
            tail_signal_v2(&SessionTailV2 {
                message_type: "idle".into(),
                finish: None,
                outcome: Some("succeeded".into()),
                tail_content: None,
            }),
            TailSignal::TurnDone
        );
        // D0-2 定案判据（评审 P1-4 + 二轮必办项 A）：idle outcome 在场且非
        // succeeded → TurnFailed（determine 层红）；缺 outcome → Fallback 回退启发式
        assert_eq!(
            tail_signal_v2(&SessionTailV2 {
                message_type: "idle".into(),
                finish: None,
                outcome: Some("failed".into()),
                tail_content: None,
            }),
            TailSignal::TurnFailed,
            "failed 收尾不得给绿信号"
        );
        assert_eq!(
            tail_signal_v2(&mk("idle", None, None)),
            TailSignal::Fallback,
            "缺 outcome 证据不足 → 回退启发式，不猜"
        );
        // 用户尾 → Running（输入刚提交）
        assert_eq!(
            tail_signal_v2(&mk("user", Some(r#"{"type":"text","text":"hi"}"#), None)),
            TailSignal::Running
        );
        // 尾 content = reasoning → Running
        assert_eq!(
            tail_signal_v2(&mk(
                "assistant",
                Some(r#"{"type":"reasoning","text":"x"}"#),
                Some("tool-calls")
            )),
            TailSignal::Running
        );
        // 尾 content = tool（非 question）→ Running
        assert_eq!(
            tail_signal_v2(&mk(
                "assistant",
                Some(r#"{"type":"tool","name":"bash","state":{"status":"completed"}}"#),
                Some("tool-calls")
            )),
            TailSignal::Running
        );
        // 尾 content = text ∧ finish=stop → TurnDone（回合收尾）
        assert_eq!(
            tail_signal_v2(&mk(
                "assistant",
                Some(r#"{"type":"text","text":"done"}"#),
                Some("stop")
            )),
            TailSignal::TurnDone
        );
        // 尾 content = text ∧ finish=tool-calls → Running（尚有后续动作）
        assert_eq!(
            tail_signal_v2(&mk(
                "assistant",
                Some(r#"{"type":"text","text":"x"}"#),
                Some("tool-calls")
            )),
            TailSignal::Running
        );
        // system 尾（无 content）→ Fallback 启发式
        assert_eq!(
            tail_signal_v2(&mk("system", None, None)),
            TailSignal::Fallback
        );
    }

    /// v2 待决 question（工具名键为 `name`，非 1.x 的 `tool`）→ WaitingForUser 语义红
    #[test]
    fn v2_pending_question_routes_to_waiting() {
        let c = r#"{"type":"tool","id":"call_1","name":"question","state":{"status":"running","input":{"questions":[{"question":"q","options":[{"label":"a"}]}]}}}"#;
        let tail = SessionTailV2 {
            message_type: "assistant".to_string(),
            finish: Some("tool-calls".to_string()),
            outcome: None,
            tail_content: Some(serde_json::from_str(c).unwrap()),
        };
        assert_eq!(tail_signal_v2(&tail), TailSignal::WaitingForUser);
        assert_eq!(
            determine_opencode_status(0.0, Some("assistant"), 0, 0, TailSignal::WaitingForUser),
            crate::session::SessionStatus::Waiting
        );
    }

    /// 评审 I1 回归锁：**仅 `name` 键、无 T3 形态**（pending 拍 input={} 的实况，
    /// F2-3）也须判待决——单查 v1 的 `tool` 键在 v2 下名字分支恒 false，
    /// 红牌会延迟到 running 拍 / 非标形态问答永不亮红
    #[test]
    fn v2_pending_question_name_key_alone_without_shape_still_waits() {
        let c = r#"{"type":"tool","id":"call_2","name":"question","state":{"status":"running","input":{}}}"#;
        let tail = SessionTailV2 {
            message_type: "assistant".to_string(),
            finish: Some("tool-calls".to_string()),
            outcome: None,
            tail_content: Some(serde_json::from_str(c).unwrap()),
        };
        assert_eq!(tail_signal_v2(&tail), TailSignal::WaitingForUser);
    }

    /// 评审 I2+I3 回归锁：user 尾文本取 `data.text`（卡片不退化为标题）；
    /// role 取**最近对话消息**而非真末条——idle 尾下 role 须为 assistant
    /// （CPU 噪声护栏 `cpu>15 && last_role!=assistant` 的前提，v1 等价语义）
    #[test]
    fn v2_user_tail_text_and_idle_tail_role() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        v2_db(&db);
        {
            let conn = Connection::open(&db).unwrap();
            ins_session(&conn, "ses_u", "E:/proj/u", "会话U", 5000);
            ins_msg(
                &conn,
                "mu1",
                "ses_u",
                "assistant",
                1,
                4100,
                &assistant_data(r#"[{"type":"text","text":"上一轮回复"}]"#, Some("stop")),
            );
            // 悬垂 user 尾：文本在 data.text 顶层、无 content[]（D0-4 迁移形态）
            ins_msg(
                &conn,
                "mu2",
                "ses_u",
                "user",
                2,
                4200,
                r#"{"time":{"created":4200},"text":"刚输入的问题"}"#,
            );
        }
        let conn = Connection::open(&db).unwrap();
        let (role, text) = get_v2_last_conversation_text(&conn, "ses_u");
        assert_eq!(role.as_deref(), Some("user"), "role=最近对话消息的 type");
        assert_eq!(text.as_deref(), Some("刚输入的问题"), "user 尾取 data.text");

        // idle 尾追加后：role 仍取最近对话消息（assistant），不得变 "idle"
        conn.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES ('mi9','ses_u','idle',3,4300,4300,'{\"outcome\":\"succeeded\"}')",
            [],
        )
        .unwrap();
        let procs = vec![fake_process(4343, "E:/proj/u")];
        let sessions = get_opencode_sessions_with_db(&db, &procs, &[opened(4343, "ses_u")]);
        assert_eq!(sessions.len(), 1);
        let s = &sessions[0];
        // 高 CPU 护栏走 determine_opencode_status：role=assistant 时 Fallback 信号
        // 下 CPU 噪声不回黄（对齐 cpu_spike_after_assistant_reply_is_not_processing）
        assert_eq!(
            determine_opencode_status(
                50.0,
                Some("assistant"),
                chrono::Utc::now().timestamp_millis(),
                chrono::Utc::now().timestamp_millis(),
                TailSignal::Fallback
            ),
            SessionStatus::Idle
        );
        // 端到端：该会话状态 Idle（idle 尾 finish 语义）且卡片文本是 user 尾
        assert_eq!(s.status, SessionStatus::Idle);
        assert_eq!(s.last_message.as_deref(), Some("刚输入的问题"));
    }

    /// 建 v2.6.6 `session_part` 拆分表（夹具辅助）
    fn create_session_part_table(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE session_part (
                 message_id TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 ordinal INTEGER NOT NULL,
                 type TEXT,
                 call_id TEXT,
                 time_created INTEGER,
                 time_updated INTEGER,
                 data TEXT NOT NULL
             );",
        )
        .unwrap();
    }

    /// v2.6.6：assistant 的 `data.content` 为空且存在 `session_part(reasoning, text)` 时，
    /// 优先取首个非空 `text`（并跳过空白 text），且截断规则与内联完全一致。
    #[test]
    fn v266_session_part_prefers_text_and_truncates_like_inline() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        create_session_part_table(&conn);
        ins_msg(
            &conn,
            "ma1",
            "ses_v266",
            "assistant",
            1,
            1000,
            &assistant_data("[]", Some("stop")),
        );
        let long_text = "中".repeat(120);
        // ordinal 0：reasoning；ordinal 1：空白 text（不得遮蔽后续非空 text）；
        // ordinal 2：缺省 data.type（从列 type 回填）的超长 text。
        conn.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data)
             VALUES ('ma1', 'ses_v266', 0, 'reasoning', NULL, 1001, 1001, '{\"type\":\"reasoning\",\"text\":\"先思考\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data)
             VALUES ('ma1', 'ses_v266', 1, 'text', NULL, 1002, 1002, '{\"text\":\"   \"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data)
             VALUES ('ma1', 'ses_v266', 2, 'text', NULL, 1003, 1003, ?1)",
            [serde_json::json!({ "text": long_text }).to_string()],
        )
        .unwrap();

        let (role, text) = get_v2_last_conversation_text(&conn, "ses_v266");
        let expected = v2_message_text(&[serde_json::json!({ "type": "text", "text": long_text })]);
        assert_eq!(role.as_deref(), Some("assistant"));
        assert_eq!(text, expected);
        assert_eq!(text.as_deref().map(|s| s.chars().count()), Some(103));
    }

    /// v2.6.6：assistant 的 `data.content` 为空且 `session_part` 只有 reasoning 时回退到 reasoning。
    #[test]
    fn v266_session_part_falls_back_to_reasoning_only() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        create_session_part_table(&conn);
        ins_msg(
            &conn,
            "ma1",
            "ses_reason",
            "assistant",
            1,
            1000,
            &assistant_data("[]", None),
        );
        conn.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data)
             VALUES ('ma1', 'ses_reason', 0, 'reasoning', NULL, 1001, 1001, '{\"text\":\"仅推理文本\"}')",
            [],
        )
        .unwrap();

        let (role, text) = get_v2_last_conversation_text(&conn, "ses_reason");
        assert_eq!(role.as_deref(), Some("assistant"));
        assert_eq!(text.as_deref(), Some("仅推理文本"));
    }

    /// 旧版 2.x 无 `session_part` 表时，内联 `data.content[]` 行为保持不变。
    #[test]
    fn v2_legacy_inline_content_without_session_part_table_unchanged() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, time_updated INTEGER, data TEXT);",
        )
        .unwrap();
        assert!(!has_session_part_table(&conn));
        ins_msg(
            &conn,
            "ma1",
            "ses_legacy",
            "assistant",
            1,
            1000,
            &assistant_data(
                r#"[{"type":"reasoning","text":"推理"},{"type":"text","text":"内联结论"}]"#,
                Some("stop"),
            ),
        );

        let (role, text) = get_v2_last_conversation_text(&conn, "ses_legacy");
        assert_eq!(role.as_deref(), Some("assistant"));
        assert_eq!(text.as_deref(), Some("内联结论"));
    }

    // ===== R03-2（2026-11-27）：回合结束证据 =====
    //
    // 纪律（brief 改动 2）：只填**已有事实**——abort 错误名 → Aborted；provider
    // error / TurnFailed → Failed；assistant 回复完（TurnDone / 纯文本尾）→
    // Completed；其余 Unknown。既不新增探测，也不以时间猜。

    /// opencode：`aborted` 错误 → `Aborted`；`idle outcome=succeeded` 收尾 →
    /// `Completed`（两者都是 Idle 绿，颜色语义零变化）。
    #[test]
    fn turn_termination_opencode_aborted_vs_completed() {
        use crate::session::TurnTermination;
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        v2_db(&db);
        {
            let conn = Connection::open(&db).unwrap();
            // 会话 A：2.x aborted（`data.error.type = aborted`）
            ins_session(&conn, "ses_abort", "E:/proj/abort", "会话 Abort", 5000);
            ins_msg(
                &conn,
                "ma1",
                "ses_abort",
                "assistant",
                1,
                4100,
                r#"{"time":{"created":4100},"content":[],"error":{"type":"aborted","message":"Aborted"}}"#,
            );
            // 会话 B：正常完成（idle + outcome=succeeded）
            ins_session(&conn, "ses_done", "E:/proj/done", "会话 Done", 5000);
            ins_msg(
                &conn,
                "mb1",
                "ses_done",
                "assistant",
                1,
                4100,
                &assistant_data(r#"[{"type":"text","text":"完成了"}]"#, Some("stop")),
            );
            ins_msg(
                &conn,
                "mb2",
                "ses_done",
                "idle",
                2,
                4200,
                r#"{"outcome":"succeeded"}"#,
            );
        }
        let procs = vec![
            fake_process(7201, "E:/proj/abort"),
            fake_process(7202, "E:/proj/done"),
        ];
        let sessions = get_opencode_sessions_with_db(
            &db,
            &procs,
            &[opened(7201, "ses_abort"), opened(7202, "ses_done")],
        );
        let by_id = |id: &str| {
            sessions.iter().find(|s| s.id == id).unwrap_or_else(|| {
                panic!(
                    "缺会话 {id}（实际 {:?}）",
                    sessions.iter().map(|s| &s.id).collect::<Vec<_>>()
                )
            })
        };
        let aborted = by_id("ses_abort");
        assert_eq!(
            aborted.status,
            crate::session::SessionStatus::Idle,
            "前提：aborted 仍判 Idle（颜色语义不改）"
        );
        assert_eq!(
            aborted.turn_termination,
            TurnTermination::Aborted,
            "aborted 错误名是宿主明确报告的用户主动中止"
        );

        let done = by_id("ses_done");
        assert_eq!(done.status, crate::session::SessionStatus::Idle);
        assert_eq!(
            done.turn_termination,
            TurnTermination::Completed,
            "idle outcome=succeeded / assistant 回复完毕 = 已完成回合"
        );
    }

    /// **R03-3（Blocker 2）**：`Fallback`（无可判尾部信号，如 assistant 纯文本尾 +
    /// 缺 `finish`）只产出启发式绿，**不是完成声明** → `Unknown`（自动接力停用）。
    ///
    /// 对照组：同一 `Fallback` 形态下**有** `finish=stop` 的 assistant 文本尾
    /// → `TailSignal::TurnDone` → `Completed`（判据是「明确成功尾部」而不是颜色）。
    #[test]
    fn turn_termination_opencode_fallback_tail_is_unknown() {
        use crate::session::TurnTermination;
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        v2_db(&db);
        {
            let conn = Connection::open(&db).unwrap();
            // 会话 A：assistant 尾**无 content 元素** → tail_signal_v2 = Fallback
            //（无任何可判尾部信号；状态由启发式判绿，证据只能是 Unknown）
            ins_session(&conn, "ses_fb", "E:/proj/fb", "会话 Fallback", 5000);
            ins_msg(
                &conn,
                "mfa1",
                "ses_fb",
                "assistant",
                1,
                4100,
                &assistant_data("[]", None),
            );
            // 会话 B：assistant 文本尾 finish=stop → TurnDone
            ins_session(&conn, "ses_stop", "E:/proj/stop", "会话 Stop", 5000);
            ins_msg(
                &conn,
                "mfb1",
                "ses_stop",
                "assistant",
                1,
                4100,
                &assistant_data(r#"[{"type":"text","text":"完成了"}]"#, Some("stop")),
            );
        }
        let procs = vec![
            fake_process(7211, "E:/proj/fb"),
            fake_process(7212, "E:/proj/stop"),
        ];
        let sessions = get_opencode_sessions_with_db(
            &db,
            &procs,
            &[opened(7211, "ses_fb"), opened(7212, "ses_stop")],
        );
        let by_id = |id: &str| {
            sessions
                .iter()
                .find(|s| s.id == id)
                .unwrap_or_else(|| panic!("缺会话 {id}"))
        };
        let fb = by_id("ses_fb");
        assert_eq!(
            fb.status,
            crate::session::SessionStatus::Idle,
            "前提：Fallback + assistant 尾仍是 Idle（颜色语义不改）"
        );
        assert_eq!(
            fb.turn_termination,
            TurnTermination::Unknown,
            "Fallback 只是启发式绿，不是完成声明 → Unknown"
        );
        let stop = by_id("ses_stop");
        assert_eq!(stop.status, crate::session::SessionStatus::Idle);
        assert_eq!(
            stop.turn_termination,
            TurnTermination::Completed,
            "对照组：明确成功尾部（finish=stop）才是 Completed"
        );
    }

    /// v2 端到端：会话列表出卡 + 状态为 Idle（真实链路，替代旧 `no such table` 全断）
    #[test]
    fn v2_sessions_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        v2_db(&db);
        {
            let conn = Connection::open(&db).unwrap();
            ins_session(&conn, "ses_a", "E:/proj/a", "会话A", 5000);
            ins_msg(
                &conn,
                "m1",
                "ses_a",
                "user",
                1,
                4000,
                r#"{"time":{"created":4000},"text":"hi"}"#,
            );
            ins_msg(
                &conn,
                "m2",
                "ses_a",
                "assistant",
                2,
                4100,
                &assistant_data(r#"[{"type":"text","text":"Hello"}]"#, Some("stop")),
            );
            ins_msg(
                &conn,
                "m3",
                "ses_a",
                "idle",
                3,
                4200,
                r#"{"outcome":"succeeded"}"#,
            );
        }
        let procs = vec![fake_process(4242, "E:/proj/a")];
        let sessions = get_opencode_sessions_with_db(&db, &procs, &[opened(4242, "ses_a")]);
        assert_eq!(
            sessions.len(),
            1,
            "v2 库须出卡（旧路径 no such table 全断）"
        );
        let s = &sessions[0];
        assert_eq!(s.id, "ses_a");
        assert_eq!(s.status, crate::session::SessionStatus::Idle);
        assert_eq!(s.last_message.as_deref(), Some("Hello"));
    }

    /// 评审二轮必办项 A 终态层（用户可见行为）：idle 非成功收尾的着色分工——
    /// 无 error 证据 → TurnFailed 红（不落启发式假绿，近期/过期都红）；有 error
    /// 证据走 failed_request_status 前置规则（provider.error 红 / aborted 绿，
    /// 既有链零改动）。2.0.22 未观测过失败 idle，本测试锁的是**分工边界语义**
    /// 而非实值形态。
    #[test]
    fn v2_idle_failed_outcome_colors_terminal_state() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        v2_db(&db);
        {
            let conn = Connection::open(&db).unwrap();
            // 会话 1：失败收尾且无任何 error 证据 → 红（TurnFailed 臂）
            ins_session(&conn, "ses_noev", "E:/proj/f", "无证据失败", 5000);
            ins_msg(
                &conn,
                "n1",
                "ses_noev",
                "user",
                1,
                4000,
                r#"{"time":{"created":4000},"text":"hi"}"#,
            );
            ins_msg(
                &conn,
                "n2",
                "ses_noev",
                "assistant",
                2,
                4100,
                &assistant_data(r#"[{"type":"text","text":"部分输出"}]"#, None),
            );
            ins_msg(
                &conn,
                "n3",
                "ses_noev",
                "idle",
                3,
                4200,
                r#"{"outcome":"failed"}"#,
            );
            // 会话 2：失败收尾 + provider 类 error → 前置规则红（与 TurnFailed 同
            // 色但不同路——前置规则优先级在先）
            ins_session(&conn, "ses_pverr", "E:/proj/f2", "服务错误", 5100);
            ins_msg(
                &conn,
                "p1",
                "ses_pverr",
                "user",
                1,
                4000,
                r#"{"time":{"created":4000},"text":"hi"}"#,
            );
            ins_msg(
                &conn,
                "p2",
                "ses_pverr",
                "assistant",
                2,
                4100,
                r#"{"time":{"created":4100},"content":[],"error":{"type":"provider.error","message":"quota"}}"#,
            );
            ins_msg(
                &conn,
                "p3",
                "ses_pverr",
                "idle",
                3,
                4200,
                r#"{"outcome":"failed"}"#,
            );
            // 会话 3：失败收尾 + aborted（用户中断类）→ 前置规则绿（既有裁决：
            // 中断是正常收尾语义）
            ins_session(&conn, "ses_abort", "E:/proj/f3", "用户中断", 5200);
            ins_msg(
                &conn,
                "a1",
                "ses_abort",
                "user",
                1,
                4000,
                r#"{"time":{"created":4000},"text":"hi"}"#,
            );
            ins_msg(
                &conn,
                "a2",
                "ses_abort",
                "assistant",
                2,
                4100,
                r#"{"time":{"created":4100},"content":[],"error":{"type":"aborted","message":"Aborted"}}"#,
            );
            ins_msg(
                &conn,
                "a3",
                "ses_abort",
                "idle",
                3,
                4200,
                r#"{"outcome":"failed"}"#,
            );
        }
        let procs = vec![
            fake_process(4343, "E:/proj/f"),
            fake_process(4344, "E:/proj/f2"),
            fake_process(4345, "E:/proj/f3"),
        ];
        let mut sessions = get_opencode_sessions_with_db(
            &db,
            &procs,
            &[
                opened(4343, "ses_noev"),
                opened(4344, "ses_pverr"),
                opened(4345, "ses_abort"),
            ],
        );
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(sessions.len(), 3);
        let by = |id: &str| sessions.iter().find(|s| s.id == id).unwrap();
        assert_eq!(
            by("ses_noev").status,
            crate::session::SessionStatus::Waiting,
            "无证据失败收尾 → 红（不落启发式假绿）"
        );
        assert_eq!(
            by("ses_pverr").status,
            crate::session::SessionStatus::Waiting,
            "provider 类 error → 前置规则红"
        );
        assert_eq!(
            by("ses_abort").status,
            crate::session::SessionStatus::Idle,
            "aborted（中断类）→ 前置规则绿（既有裁决语义）"
        );
    }

    /// 混合库分派：v1 冻结表 + v2 表并存 → 走 v2（超集），1.x 历史会话仍可读
    /// （D0-4 实证：session_v2 覆盖全部 1.x 会话）
    #[test]
    fn mixed_db_dispatches_to_v2_superset() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        v2_db(&db);
        {
            let conn = Connection::open(&db).unwrap();
            // v1 冻结表也在场（内容为 1.x 遗留；v2 已含其投影）
            conn.execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT, time_updated INTEGER);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
                 CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session VALUES ('ses_legacy','p1','E:/proj/legacy','旧会话',100)",
                [],
            )
            .unwrap();
            // v2 侧含该 1.x 会话的迁移投影（无 idle 列填充，末条 assistant finish=stop）
            ins_session(&conn, "ses_legacy", "E:/proj/legacy", "旧会话", 100);
            ins_msg(
                &conn,
                "lm1",
                "ses_legacy",
                "assistant",
                1,
                100,
                &assistant_data(r#"[{"type":"text","text":"旧回复"}]"#, Some("stop")),
            );
        }
        let procs = vec![fake_process(99, "E:/proj/legacy")];
        let sessions = get_opencode_sessions_with_db(&db, &procs, &[opened(99, "ses_legacy")]);
        assert_eq!(sessions.len(), 1, "混合库须走 v2 且 1.x 历史会话可读");
        assert_eq!(sessions[0].id, "ses_legacy");
        assert_eq!(sessions[0].status, crate::session::SessionStatus::Idle);
        assert_eq!(sessions[0].last_message.as_deref(), Some("旧回复"));
    }

    // ==== #151 回报打标（时间关联，全工具化）：build_session_from_row 内联打标 ====
    // 同源注入：get_opencode_sessions_with_db 打开的就是传入的临时库，打标经
    // child_updated_anchors_conn(conn, …) 复用同一连接查询。测试因此不切 HOME、
    // 不触 dirs::home_dir（Windows 亦不读用户目录），临时库是唯一数据源。

    /// 主库 v2 schema + 同库子会话锚（parent_id 指向 sid）。
    /// `child_updated=None` → 只建绿主会话、不落子行（锚收集空态）。
    fn green_main_db_with_anchor(
        path: &std::path::Path,
        sid: &str,
        ts: i64,
        child_updated: Option<i64>,
    ) {
        v2_db(path);
        let conn = Connection::open(path).unwrap();
        // 真 2.x session_v2 含 parent_id；共享 v2_db 夹具未建此列，本组用例补齐
        conn.execute_batch("ALTER TABLE session_v2 ADD COLUMN parent_id TEXT;")
            .unwrap();
        ins_session(&conn, sid, "E:/proj/r", "打标会话", ts);
        ins_msg(
            &conn,
            "m1",
            sid,
            "assistant",
            1,
            ts,
            &assistant_data(r#"[{"type":"text","text":"回报完成"}]"#, Some("stop")),
        );
        if let Some(updated) = child_updated {
            conn.execute(
                "INSERT INTO session_v2 (id, parent_id, time_updated) VALUES ('child-1', ?1, ?2)",
                rusqlite::params![sid, updated],
            )
            .unwrap();
        }
        drop(conn);
    }

    /// 子会话 time_updated 距父末条 5s（窗内）→ 打标 true
    #[test]
    fn report_flag_true_when_child_updated_within_window() {
        let tmp = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let sid = "ses_oc_report_true_5f3a";
        let main = tmp.path().join("main.db");
        green_main_db_with_anchor(&main, sid, now, Some(now - 5_000));
        let sessions = get_opencode_sessions_with_db(
            &main,
            &[fake_process(11, "E:/proj/r")],
            &[opened(11, sid)],
        );
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].status,
            SessionStatus::Idle,
            "前置：finish=stop → 绿"
        );
        assert!(
            sessions[0].last_message_subagent_report,
            "子会话 time_updated 距父末条 5s（<90s 窗）→ 打标"
        );
    }

    /// 同库锚窗外（10 分钟前）/ 库内无子会话锚 → false；两个临时库均显式传入解析入口。
    /// 注意：「锚库缺失」不再能作为独立形态经解析入口覆盖——同源连接下锚库即主库，
    /// 主库缺失时入口先行空态返回；该路径由 subagents::opencode 的
    /// `child_updated_anchors_with(missing.db)` 单测覆盖。
    #[test]
    fn report_flag_false_when_stale_or_without_child_anchor() {
        let tmp = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let sid = "ses_oc_report_false_5f3b";

        // 窗外锚
        let stale_db = tmp.path().join("stale.db");
        green_main_db_with_anchor(&stale_db, sid, now, Some(now - 600_000));
        let stale = get_opencode_sessions_with_db(
            &stale_db,
            &[fake_process(11, "E:/proj/r")],
            &[opened(11, sid)],
        );

        // 无子会话锚（同库无 parent_id 子行 → child_updated_anchors_conn 空态）
        let none_db = tmp.path().join("none.db");
        green_main_db_with_anchor(&none_db, sid, now, None);
        let none = get_opencode_sessions_with_db(
            &none_db,
            &[fake_process(11, "E:/proj/r")],
            &[opened(11, sid)],
        );

        assert_eq!(stale.len(), 1);
        assert!(
            !stale[0].last_message_subagent_report,
            "子会话 time_updated 距父末条 10 分钟（窗外）→ false"
        );
        assert_eq!(none.len(), 1);
        assert!(
            !none[0].last_message_subagent_report,
            "无子会话锚（child_updated_anchors_conn 空态）→ false"
        );
    }

    /// 同 SID 双库隔离：两个临时库都只有同一个父会话 SID、父行 time_updated 相同，
    /// 仅 A 库多一条窗内（5s 前）子会话锚 → 各自经 get_opencode_sessions_with_db
    /// 读取后，A 打标 true、B 打标 false。两库均由绝对路径显式传入，不切 HOME、
    /// 不触真实用户目录；A 的 true 不因 B 的存在而成立，反之亦然。
    #[test]
    fn same_sid_two_temp_dbs_flag_only_the_db_with_window_anchor() {
        let tmp = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let sid = "ses_oc_report_pair_5f3c";
        let proc = fake_process(11, "E:/proj/r");
        let observations = [opened(11, sid)];

        // A：窗内锚（子会话 5s 前更新）
        let anchored_db = tmp.path().join("anchored.db");
        green_main_db_with_anchor(&anchored_db, sid, now, Some(now - 5_000));
        let anchored =
            get_opencode_sessions_with_db(&anchored_db, std::slice::from_ref(&proc), &observations);

        // B：同 SID、同父末条时刻，但库内无子会话锚
        let bare_db = tmp.path().join("bare.db");
        green_main_db_with_anchor(&bare_db, sid, now, None);
        let bare =
            get_opencode_sessions_with_db(&bare_db, std::slice::from_ref(&proc), &observations);

        // 前置：两库各自都只出这一张同 ID 的绿卡（锚只影响打标，不影响出卡）
        assert_eq!(anchored.len(), 1, "锚库须出卡");
        assert_eq!(bare.len(), 1, "无锚库须出卡");
        assert_eq!(anchored[0].id, sid);
        assert_eq!(bare[0].id, sid);
        assert_eq!(anchored[0].status, SessionStatus::Idle);
        assert_eq!(bare[0].status, SessionStatus::Idle);

        assert!(
            anchored[0].last_message_subagent_report,
            "窗内子会话锚（5s）→ 打标 true"
        );
        assert!(
            !bare[0].last_message_subagent_report,
            "同 SID 但库内无子会话锚 → 打标 false（按传入库判定，不回落默认 HOME）"
        );
    }
}

#[cfg(test)]
mod matching_tests {
    use super::*;
    use crate::session::ProcessForm;

    fn fake_process(pid: u32, cwd: &str) -> AgentProcess {
        AgentProcess {
            pid,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from(cwd)),
            form: ProcessForm::Cli,
            exe: None,
        }
    }

    /// 观察辅助：确认窗口 pid 打开着会话 sid（R1 观察驱动匹配的测试输入）
    fn opened(
        pid: u32,
        sid: &str,
    ) -> (
        u32,
        crate::monitor::opencode_observation::ResolvedObservation,
    ) {
        (
            pid,
            crate::monitor::opencode_observation::ResolvedObservation::Opened {
                session_id: sid.to_string(),
                directory: None,
            },
        )
    }

    /// 观察辅助：窗口未知（未装插件 / 读失败 / 过期）
    fn unknown(
        pid: u32,
    ) -> (
        u32,
        crate::monitor::opencode_observation::ResolvedObservation,
    ) {
        (
            pid,
            crate::monitor::opencode_observation::ResolvedObservation::Unknown,
        )
    }

    /// 最小 schema 夹具 DB：仅建解析器 SQL 引用的表/列；message/part 允许为空。
    /// project 表留空（session 行硬编码 project_id='p1' 但不插 project 行）= project 回退段不触发
    fn fixture_db(path: &std::path::Path, sessions: &[(&str, &str, &str, i64)]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT, time_updated INTEGER);
             CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT, name TEXT);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, data TEXT, time_created INTEGER);",
        )
        .unwrap();
        for (id, dir, title, ts) in sessions {
            conn.execute(
                "INSERT INTO session (id, project_id, directory, title, time_updated) VALUES (?1,'p1',?2,?3,?4)",
                rusqlite::params![id, dir, title, ts],
            )
            .unwrap();
        }
    }

    /// §4.3 前置规则端到端（取证形态 ses_f5574c39：末条消息 = 0 part 空 assistant
    /// 占位行且带 data.error，尾部 part 停留在 user 文本 → 部件规则判 Running 黄；
    /// error 判定须优先）：APIError → Waiting 红；MessageAbortedError（主动 Esc）→ Idle 绿
    #[test]
    fn failed_request_red_and_abort_green_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        fixture_db(
            &db,
            &[
                ("ses_fail", "C:/Users/x/F", "失败会话", 2000),
                ("ses_abort", "C:/Users/x/G", "中止会话", 2000),
            ],
        );
        let conn = Connection::open(&db).unwrap();
        let err_api = r#"{"name":"APIError","data":{"message":"Invalid API key."}}"#;
        let err_abort = r#"{"name":"MessageAbortedError","data":{"message":"Aborted"}}"#;
        for (ses, err) in [("ses_fail", err_api), ("ses_abort", err_abort)] {
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, 100, '{\"role\":\"user\"}')",
                rusqlite::params![format!("mu_{ses}"), ses],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part (id, message_id, session_id, data, time_created) VALUES (?1, ?2, ?3, '{\"type\":\"text\",\"text\":\"跑一下\"}', 101)",
                rusqlite::params![format!("pu_{ses}"), format!("mu_{ses}"), ses],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, 200, ?3)",
                rusqlite::params![
                    format!("ma_{ses}"),
                    ses,
                    format!(r#"{{"role":"assistant","error":{err}}}"#)
                ],
            )
            .unwrap();
        }
        drop(conn);
        let procs = vec![
            fake_process(11, "C:\\Users\\x\\F"),
            fake_process(22, "C:\\Users\\x\\G"),
        ];
        let sessions = get_opencode_sessions_with_db(
            &db,
            &procs,
            &[opened(11, "ses_fail"), opened(22, "ses_abort")],
        );
        assert_eq!(sessions.len(), 2, "两会话各一张卡");
        for s in &sessions {
            match s.id.as_str() {
                "ses_fail" => {
                    assert_eq!(
                        s.status,
                        crate::session::SessionStatus::Waiting,
                        "失败请求挂红（需要用户介入）"
                    );
                    let msg = s.last_message.as_deref().unwrap_or("");
                    assert!(
                        msg.contains("APIError") && msg.contains("Invalid API key"),
                        "失败卡消息行显示错误摘要，实际：{msg}"
                    );
                }
                "ses_abort" => assert_eq!(
                    s.status,
                    crate::session::SessionStatus::Idle,
                    "主动中止不提示（绿）"
                ),
                other => panic!("意外会话 {other}"),
            }
        }
    }

    /// 2026-09-09 事故回归锁（R1 观察驱动版）：同目录双开两会话，两窗各得**真实打开**
    /// 的那张卡（pid↔id 绑定逐一对位，不再靠「最新行配第一个进程」的目录猜测）。
    /// 旧规则红：proc11 会被配给最新行 ses_new，而窗口 11 实际打开的是 ses_old
    #[test]
    fn same_dir_dual_sessions_both_surfaced() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        fixture_db(
            &db,
            &[
                ("ses_new", "C:/Users/x/Desktop/苏州", "公司股东查询", 2000),
                (
                    "ses_old",
                    "C:/Users/x/Desktop/苏州",
                    "查看公司2025年末总资产",
                    1000,
                ),
            ],
        );
        let procs = vec![
            fake_process(11, "C:\\Users\\x\\Desktop\\苏州"),
            fake_process(22, "C:\\Users\\x\\Desktop\\苏州"),
        ];
        // 窗口 11 打开旧会话 ses_old，窗口 22 打开新会话 ses_new（与历史新旧无关）
        let observations = &[opened(11, "ses_old"), opened(22, "ses_new")];
        let sessions = get_opencode_sessions_with_db(&db, &procs, observations);
        assert_eq!(sessions.len(), 2, "两个终端两张卡");
        let by_pid = |pid: u32| sessions.iter().find(|s| s.pid == pid).unwrap();
        assert_eq!(
            by_pid(11).id,
            "ses_old",
            "窗口 11 必须出它真实打开的 ses_old（不是目录最新）"
        );
        assert_eq!(
            by_pid(22).id,
            "ses_new",
            "窗口 22 必须出它真实打开的 ses_new"
        );
    }

    /// 回归：不同目录双开各配各的（观察驱动，既有「各得一张卡」不回退）
    #[test]
    fn distinct_dirs_each_matched() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        fixture_db(
            &db,
            &[
                ("ses_a", "C:/Users/x/A", "会话A", 2000),
                ("ses_b", "C:/Users/x/B", "会话B", 1000),
            ],
        );
        let procs = vec![
            fake_process(11, "C:\\Users\\x\\A"),
            fake_process(22, "C:\\Users\\x\\B"),
        ];
        let sessions =
            get_opencode_sessions_with_db(&db, &procs, &[opened(11, "ses_a"), opened(22, "ses_b")]);
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().any(|s| s.id == "ses_a"));
        assert!(sessions.iter().any(|s| s.id == "ses_b"));
    }

    /// R1 替换「单进程取同目录最新」旧断言（附件约束 6/8）：未装插件的 TUI（无观察 =
    /// 未知）**不得**用目录/最新历史补活跃卡——旧规则会捡 ses_new（红）；历史会话
    /// 仍按 ID 可读（观察确认后出卡），历史读路径不回退
    #[test]
    fn no_observation_never_picks_newest_and_history_stays_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        fixture_db(
            &db,
            &[
                ("ses_new", "C:/Users/x/Desktop/苏州", "公司股东查询", 2000),
                (
                    "ses_old",
                    "C:/Users/x/Desktop/苏州",
                    "查看公司2025年末总资产",
                    1000,
                ),
            ],
        );
        let proc = fake_process(11, "C:\\Users\\x\\Desktop\\苏州");
        // 未知观察（未装插件 / 读失败 / 过期）：零活跃卡，不冒充旧会话
        let sessions =
            get_opencode_sessions_with_db(&db, std::slice::from_ref(&proc), &[unknown(11)]);
        assert!(
            sessions.is_empty(),
            "未知观察不得用目录猜测补卡（旧规则会捡 ses_new）"
        );
        // 同一历史会话按确认的观察仍可读（历史读路径回归）
        let sessions = get_opencode_sessions_with_db(
            &db,
            std::slice::from_ref(&proc),
            &[opened(11, "ses_old")],
        );
        assert_eq!(sessions.len(), 1, "按确认 ID 历史会话仍可读");
        assert_eq!(sessions[0].id, "ses_old");
    }

    // ==== 丁T1 · 待决 question 端到端（DB fixture）====

    /// 端到端主判据（丁T1）：`part` 表尾部是待决 question part → 会话卡 Waiting 红。
    /// 夹具用 2026-09-21 本机 part 表实测形态（tool=question，state.status=pending/
    /// running，input.questions 结构化数组，无 metadata）
    #[test]
    fn pending_question_part_end_to_end_is_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        fixture_db(&db, &[("ses_q", "C:/Users/x/Q", "问答会话", 2000)]);
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data) VALUES ('m1','ses_q',100,'{\"role\":\"assistant\"}')",
            [],
        )
        .unwrap();
        let part = serde_json::json!({
            "type": "tool",
            "callID": "call_00_pending",
            "tool": "question",
            "state": {
                "status": "running",
                "input": {"questions": [{"header": "Build output folder", "question": "Which folder?", "options": [{"label": "dist", "description": "d"}, {"label": "out", "description": "o"}]}]},
                "time": {"start": 1783326720870i64}
            }
        });
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, data, time_created) VALUES ('prt_q1','m1','ses_q',?1,1783326720870)",
            rusqlite::params![part.to_string()],
        )
        .unwrap();
        drop(conn);

        let sessions = get_opencode_sessions_with_db(
            &db,
            &[fake_process(11, "C:\\Users\\x\\Q")],
            &[opened(11, "ses_q")],
        );
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].status,
            crate::session::SessionStatus::Waiting,
            "待决 question 尾部必须红灯（终端在等用户作答）"
        );
    }

    /// 端到端回归（丁T1「运行中不误红灯」）：已答 question（completed +
    /// metadata.answers）与普通工具调用尾部都**不得**红灯。
    /// 已答尾部回落到 Running 黄（question 是 tool 部件）
    #[test]
    fn answered_question_end_to_end_is_not_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        fixture_db(
            &db,
            &[
                ("ses_done", "C:/Users/x/D", "已答会话", 2000),
                ("ses_bash", "C:/Users/x/B", "普通工具会话", 2000),
            ],
        );
        let conn = Connection::open(&db).unwrap();
        for (mid, ses, data, ts) in [
            (
                "md1",
                "ses_done",
                serde_json::json!({
                    "type": "tool",
                    "tool": "question",
                    "state": {
                        "status": "completed",
                        "input": {"questions": [{"question": "Which folder?", "options": [{"label": "out"}]}]},
                        "metadata": {"answers": [["out"]], "truncated": false},
                        "time": {"start": 1783326720870i64, "end": 1783326749518i64}
                    }
                })
                .to_string(),
                1783326749518i64,
            ),
            (
                "md2",
                "ses_bash",
                serde_json::json!({
                    "type": "tool",
                    "tool": "bash",
                    "state": {"status": "running", "input": {"command": "ls"}}
                })
                .to_string(),
                1783326749518i64,
            ),
        ] {
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, 100, '{\"role\":\"assistant\"}')",
                rusqlite::params![mid, ses],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part (id, message_id, session_id, data, time_created) VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![format!("prt_{mid}"), mid, ses, data, ts],
            )
            .unwrap();
        }
        drop(conn);

        let sessions = get_opencode_sessions_with_db(
            &db,
            &[
                fake_process(11, "C:\\Users\\x\\D"),
                fake_process(22, "C:\\Users\\x\\B"),
            ],
            &[opened(11, "ses_done"), opened(22, "ses_bash")],
        );
        assert_eq!(sessions.len(), 2);
        for s in &sessions {
            assert_ne!(
                s.status,
                crate::session::SessionStatus::Waiting,
                "{}：已答/普通工具尾部不得红灯（运行中不误报）",
                s.id
            );
        }
    }
}

/// R1 窗口观察驱动匹配（TDD）：活跃卡只能来自「已核验窗口观察的 sessionID」。
/// 证据与设计约束见 monitor::opencode_observation 模块文档与 R0/R0b 探测证据；
/// 本模块锁**解析器消费侧**的看板行为（采集侧测试在 observation 模块内）。
#[cfg(test)]
mod window_observation_tests {
    use super::*;
    use crate::monitor::opencode_observation::ResolvedObservation;
    use crate::session::ProcessForm;

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_scan_window_identity_requires_current_generation_and_endpoint() {
        use super::super::opencode_observation::{ObservationView, WindowObservation};
        use crate::adapter::scan_bus;
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        use crate::adapter::opencode::OpenCodeSummaryState;
        let previous =
            scan_bus::publish_window_fixture_with(&[(11, "boot", "ses_A")], |_, windows| {
                windows.active[0].summary_state = OpenCodeSummaryState::Empty;
            });
        let creation = previous.window_creations[&11];
        let mut view = ObservationView::default();
        view.claims.insert(11, "boot".into());
        let mut obs = WindowObservation {
            pid: 11,
            boot_id: "boot".into(),
            started_at_ms: 1000,
            observed_at_ms: 2000,
            process_creation: Some(creation),
            route: opened(11, "ses_A").1,
        };
        view.observations.insert(11, obs.clone());
        let current = HashMap::from([(11, (1000, creation))]);
        let scan = |view: &ObservationView, captured: &HashMap<u32, (i64, u64)>, now| {
            scan_windows(
                &[fake_process(11, "/wrong")],
                captured,
                view,
                now,
                Some(&previous),
            )
        };
        let (rows, windows) = scan(&view, &current, 2001);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].project_path.is_empty());
        assert_eq!(windows.active.len(), 1);
        for facts in [
            HashMap::new(),
            HashMap::from([(11, (1000, creation + 1))]),
            HashMap::from([(11, (2000, creation))]),
        ] {
            assert!(scan(&view, &facts, 2001).0.is_empty());
        }
        view.claims.insert(11, "new-boot".into());
        assert!(scan(&view, &current, 2001).0.is_empty());
        view.claims.insert(11, "boot".into());
        let (rows, stale) = scan(&view, &current, 99999);
        assert!(rows.is_empty());
        assert_eq!(stale.disconnected.len(), 1);
        assert_eq!(
            stale.disconnected[0].0.summary_state,
            OpenCodeSummaryState::Unknown
        );
        view.observations.clear();
        obs.route = retained(11, "ses_A").1;
        view.disconnected.insert(11, obs.clone());
        let (rows, lost) = scan(&view, &current, 99999);
        assert!(rows.is_empty());
        assert_eq!(lost.disconnected.len(), 1);
        assert!(!lost.disconnected[0].1.jump_supported);
        view.disconnected.clear();
        obs.route = ResolvedObservation::Home;
        view.observations.insert(11, obs.clone());
        let (rows, home) = scan(&view, &current, 2001);
        assert!(rows.is_empty() && home.disconnected.is_empty());
        view = ObservationView {
            unstable: true,
            ..Default::default()
        };
        let (rows, busy) = scan(&view, &current, 2001);
        assert!(rows.is_empty() && busy.unstable && busy.active.is_empty());
        assert_eq!(busy.disconnected.len(), 1);
        scan_bus::reset_for_test();
    }

    fn fake_process(pid: u32, cwd: &str) -> AgentProcess {
        AgentProcess {
            pid,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from(cwd)),
            form: ProcessForm::Cli,
            exe: None,
        }
    }

    fn opened(pid: u32, sid: &str) -> (u32, ResolvedObservation) {
        (
            pid,
            ResolvedObservation::Opened {
                session_id: sid.to_string(),
                directory: None,
            },
        )
    }

    /// 保留态观察（复审 M2）：读失败超阈值时解析层给出的「最后确认打开态」
    fn retained(pid: u32, sid: &str) -> (u32, ResolvedObservation) {
        (
            pid,
            ResolvedObservation::Retained {
                session_id: sid.to_string(),
                directory: None,
            },
        )
    }

    fn home(pid: u32) -> (u32, ResolvedObservation) {
        (pid, ResolvedObservation::Home)
    }

    fn unknown(pid: u32) -> (u32, ResolvedObservation) {
        (pid, ResolvedObservation::Unknown)
    }

    /// R1 夹具（任务简报原文）：同目录存 A、B，B 更新更晚**且仍待答**（pending
    /// question part → 旧规则会把它当「目录最新会话」捡上板，且是红灯卡）。
    /// A 是更旧的空闲会话（assistant finish 收尾）。
    fn obs_fixture_db(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT, time_updated INTEGER);
             CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT, name TEXT);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, data TEXT, time_created INTEGER);",
        )
        .unwrap();
        for (id, title, ts) in [("ses_a", "空闲会话A", 1000), ("ses_b", "待答会话B", 2000)]
        {
            conn.execute(
                "INSERT INTO session (id, project_id, directory, title, time_updated) VALUES (?1,'p1',?2,?3,?4)",
                rusqlite::params![id, "C:/Users/x/Desktop/苏州", title, ts],
            )
            .unwrap();
        }
        // A：assistant 文本回复收尾（无 step 部件 → Fallback → 完成即绿 Idle）
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data) VALUES ('ma1','ses_a',1000,'{\"role\":\"assistant\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, data, time_created) VALUES ('pa1','ma1','ses_a','{\"type\":\"text\",\"text\":\"已回复\"}',1001)",
            [],
        )
        .unwrap();
        // B：pending question part（待答红灯证据，形态取 2026-09-21 实测样本）
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data) VALUES ('mb1','ses_b',2000,'{\"role\":\"assistant\"}')",
            [],
        )
        .unwrap();
        let question = serde_json::json!({
            "type": "tool",
            "callID": "call_r1_pending",
            "tool": "question",
            "state": {
                "status": "running",
                "input": {"questions": [{"question": "Which folder?", "options": [{"label": "dist"}, {"label": "out"}]}]}
            }
        });
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, data, time_created) VALUES ('pb1','mb1','ses_b',?1,2001)",
            rusqlite::params![question.to_string()],
        )
        .unwrap();
        drop(conn);
    }

    const DIR_WIN: &str = "C:\\Users\\x\\Desktop\\苏州";

    // 同一个 SID 可存在于独立服务和默认库中；窗口观察本身不证明数据源同一。
    async fn independent_window_with_colliding_default_session() -> Vec<Session> {
        use crate::services::opencode_native::client::NativeClient;
        use crate::services::opencode_native::types::{RuntimeKey, ServiceDescriptor};
        use axum::{routing::get, Json, Router};

        // 回环服务使用独立正文，且只接收固定 SID 的只读请求。
        let app = Router::new()
            .route("/api/session/ses_a", get(|| async {
                Json(serde_json::json!({"data": {"id": "ses_a", "title": "B1 独立标题", "location": {"directory": DIR_WIN}}}))
            }))
            .route("/api/session/ses_a/message", get(|| async {
                Json(serde_json::json!({"data": [{"type": "assistant", "id": "b1-message", "time": {"created": 2000}, "content": [{"type": "text", "text": "B1 独立消息"}]}], "cursor": null}))
            }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = NativeClient::new(ServiceDescriptor {
            runtime: RuntimeKey {
                service_id: "b1-isolated".into(),
                pid: 11,
                started_at_ms: 1,
            },
            endpoint: format!("http://{address}").parse().unwrap(),
            password: "fixture-only".into(),
            version: String::new(),
            explicit: true,
        })
        .unwrap();
        let native_session = client.read_json("/api/session/ses_a", &[]).await.unwrap();
        let native_messages = client
            .read_json("/api/session/ses_a/message", &[])
            .await
            .unwrap();
        assert_eq!(native_session["data"]["id"], "ses_a");
        assert_eq!(native_session["data"]["title"], "B1 独立标题");
        assert_eq!(
            native_messages["data"][0]["content"][0]["text"],
            "B1 独立消息"
        );
        server.abort();
        // 已从 B1 独立服务只读核验的展示字段：这是可上面板的同源证据。
        let b1_title = native_session["data"]["title"].as_str().map(str::to_string);
        let b1_message = native_messages["data"][0]["content"][0]["text"]
            .as_str()
            .map(str::to_string);
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        obs_fixture_db(&db);
        // 默认库同 SID 标题/摘要与上一步 B1 正文不同（"空闲会话A"/"已回复"），
        // 观察只证明窗口停在 ses_a，不证明它与默认库同源。严模式禁止默认库内容回退；
        // 仅注入已核验的 B1 展示字段，B1 路径不被误伤（标题/消息可来自 B1）。
        let mut evidence = DisplayEvidence::unverified();
        evidence.verify("ses_a", b1_title, b1_message);
        get_opencode_sessions_with_db_and_evidence(
            &db,
            &[fake_process(11, DIR_WIN)],
            &[opened(11, "ses_a")],
            &evidence,
        )
    }

    #[tokio::test]
    async fn independent_window_does_not_display_unverified_default_db_title() {
        let sessions = independent_window_with_colliding_default_session().await;
        assert!(
            sessions.iter().all(|session| matches!(
                session.title.as_deref(),
                None | Some("") | Some("B1 独立标题")
            )),
            "缺少同源证据时标题必须留空或来自 B1，实际: {:?}",
            sessions
                .iter()
                .map(|session| &session.title)
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn independent_window_does_not_display_unverified_default_db_message() {
        let sessions = independent_window_with_colliding_default_session().await;
        assert!(
            sessions.iter().all(|session| matches!(
                session.last_message.as_deref(),
                None | Some("") | Some("B1 独立消息")
            )),
            "缺少同源证据时最近消息必须留空或来自 B1，实际: {:?}",
            sessions
                .iter()
                .map(|session| &session.last_message)
                .collect::<Vec<_>>()
        );
    }

    /// R1 主判据一（任务简报）：首页/未知观察 → 零活跃卡——空窗口**不得**捡同目录的
    /// 旧会话冒充当前。旧规则红：cwd 匹配会给 11 配最新行 ses_b（待答红卡）、22 配 ses_a
    #[test]
    fn empty_window_does_not_claim_old_session() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        obs_fixture_db(&db);
        let procs = vec![fake_process(11, DIR_WIN), fake_process(22, DIR_WIN)];
        // 窗口 11 停在首页（权威「无」）；窗口 22 读失败/未装插件（未知 ≠ 首页）
        let observations = &[home(11), unknown(22)];
        let sessions = get_opencode_sessions_with_db(&db, &procs, observations);
        assert!(
            sessions.is_empty(),
            "首页/未知观察必须零活跃卡，实际出了 {} 张：{:?}",
            sessions.len(),
            sessions.iter().map(|s| (&s.id, s.pid)).collect::<Vec<_>>()
        );
    }

    /// R1 主判据二（任务简报）：打开空闲 A 时**只出 A 卡**——已打开会话即使空闲也出卡，
    /// 且更新更晚、仍待答的历史 B 不得反客为主（旧规则按「同目录最新」会捡 B）
    #[test]
    fn opened_idle_session_wins_over_newer_history() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        obs_fixture_db(&db);
        let sessions = get_opencode_sessions_with_db(
            &db,
            &[fake_process(11, DIR_WIN)],
            &[opened(11, "ses_a")],
        );
        assert_eq!(sessions.len(), 1, "只出打开的那张卡");
        assert_eq!(
            sessions[0].id, "ses_a",
            "出的是被打开的空闲 A，不是最新历史 B"
        );
        assert_eq!(sessions[0].pid, 11);
        assert_eq!(
            sessions[0].status,
            SessionStatus::Idle,
            "空闲的已打开会话出绿卡（空闲也出卡）"
        );
    }

    /// 切换 / 回首页 / 退出的确定性快照序列：同库同进程，三拍各按真实打开情况更新
    #[test]
    fn switch_home_exit_sequence_updates_cards() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        obs_fixture_db(&db);
        let proc = fake_process(11, DIR_WIN);

        // 拍 1：打开 A → 出 A
        let s1 =
            get_opencode_sessions_with_db(&db, std::slice::from_ref(&proc), &[opened(11, "ses_a")]);
        assert_eq!(s1.len(), 1);
        assert_eq!(s1[0].id, "ses_a");

        // 拍 2：切到 B → 出 B（A 卡消失，不是两张并存）
        let s2 =
            get_opencode_sessions_with_db(&db, std::slice::from_ref(&proc), &[opened(11, "ses_b")]);
        assert_eq!(s2.len(), 1, "切换后只出当前会话");
        assert_eq!(s2[0].id, "ses_b");
        assert_eq!(
            s2[0].status,
            SessionStatus::Waiting,
            "待答的已打开会话复用既有状态解析（红灯）"
        );

        // 拍 3：关掉最后一个会话标签回首页 → 无卡
        let s3 = get_opencode_sessions_with_db(&db, std::slice::from_ref(&proc), &[home(11)]);
        assert!(s3.is_empty(), "首页不冒充旧会话");

        // 拍 4：退出（进程消失）→ 无卡（L1 零进程早退）
        let s4 = get_opencode_sessions_with_db(&db, &[], &[opened(11, "ses_a")]);
        assert!(s4.is_empty(), "退出的窗口不出卡");
    }

    /// 迟到观察不复活旧卡：观察按 pid 对位，pid 不在进程列表（窗口已退）时观察作废；
    /// 同 pid 的新窗口在新鲜观察到达前是未知 → 无卡（不沿用上一窗的会话）
    #[test]
    fn late_observation_does_not_resurrect_card() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        obs_fixture_db(&db);
        // pid 11 已退出（进程列表只有 22）：给 11 的观察不得为 22 产卡
        let procs = vec![fake_process(22, DIR_WIN)];
        let observations = &[opened(11, "ses_a"), unknown(22)];
        let sessions = get_opencode_sessions_with_db(&db, &procs, observations);
        assert!(
            sessions.is_empty(),
            "迟到/错位观察不得复活旧窗口的卡（pid 对位是唯一依据）"
        );
    }

    /// 超过新鲜度的最后确认记录不能作为活跃窗口观察输出。
    #[test]
    fn stale_retained_observation_does_not_produce_active_card() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        obs_fixture_db(&db);
        let proc = fake_process(11, DIR_WIN);

        let fresh =
            get_opencode_sessions_with_db(&db, std::slice::from_ref(&proc), &[opened(11, "ses_a")]);
        assert_eq!(fresh.len(), 1, "前置：新鲜打开观察出卡");
        assert_eq!(fresh[0].id, "ses_a");

        let stale = get_opencode_sessions_with_db(
            &db,
            std::slice::from_ref(&proc),
            &[retained(11, "ses_a")],
        );
        assert!(stale.is_empty(), "过期的最后确认记录不可冒充活跃卡");
    }

    /// 重新获得新鲜观察后，同一会话可以再次上板。
    #[test]
    fn fresh_observation_after_retained_restores_active_card() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        obs_fixture_db(&db);
        let proc = fake_process(11, DIR_WIN);

        let _ = get_opencode_sessions_with_db(
            &db,
            std::slice::from_ref(&proc),
            &[retained(11, "ses_a")],
        );
        let restored =
            get_opencode_sessions_with_db(&db, std::slice::from_ref(&proc), &[opened(11, "ses_a")]);
        assert_eq!(restored.len(), 1, "恢复新鲜观察后重新出卡");
        assert_eq!(restored[0].id, "ses_a");
        assert_eq!(restored[0].pid, 11);
    }
}
/// 复评 M-2：**实机验证占位**（`#[ignore]`——常规门禁只编译不跑）。
///
/// 验证目标：opencode 问答待决窗口内 `pending_question_part` 判据**真实可达**，
/// 且答题后状态回落。
///
/// 机理（本机 part 表独立复跑，见 `pending_question_part` 文档）：
/// `state.time.start - part.time_created` ∈ [5ms, 3970ms]——part 行在**工具启动时**
/// 即落盘，故待决窗口内该行存在且 `state.status ∈ {pending, running}`；
/// 「只见过 completed/error」是终态快照的观感。
///
/// 实跑前置（人工）：
/// 1. `opencode` 已安装且在 PATH；本机 `~/.local/share/opencode/opencode.db` 可读；
/// 2. 需要一个会在会话中调用 `question` 工具的 prompt（如「构建产物放哪个目录？
///    请用 question 工具问我」）；
/// 3. **人工作答**：脚本无法代答（本题验证的正是「未被作答」的窗口）。
///
/// 跑法：`cargo test --lib opencode_question_live -- --ignored --nocapture`
///
/// **本用例当前是「探查占位」，不是自动化断言**（复审 M-3：注释与代码必须一致——
/// 原先这里写的「断言口径」承诺了两条断言而代码只有打印，已改正如实）：
/// 它只做三件事——① 校验 opencode.db 在场（不在则打印跳过）；② 只读扫描 part 表，
/// 打印所有**待决** question part（session + status）；③ 打印本轮是否命中。
/// 人工据此核对「待决窗口内确实存在 pending/running 的 question part」
/// （即 `pending_question_part` 的判据可达），以及答题后该行转为 completed/error。
///
/// **待补的自动断言**（实机跑通后固化，届时才把上面的打印升级为 assert）：
/// - 触发 question 后**轮询期间**至少一拍 status == Waiting（语义红）；
/// - 人工作答完成后，后续拍 status 不再为 Waiting（回落）。
///
/// 之所以现在不写死断言：需要一个受控的触发/作答时序（自动驱动 opencode 会话 +
/// 模拟用户按键），属实机探测工作量，超 T1 范围。
///
/// 本测试只读真实 DB、零写入；不构造夹具（夹具已在
/// `pending_question_part_end_to_end_is_waiting` 覆盖）。
#[cfg(test)]
mod live_probe_tests {
    use super::*;

    #[test]
    #[ignore = "实机验证：spawn opencode → 触发 question → 待决期间判 Waiting、答题后回落（前置=opencode 已装 + 人工触发/作答）"]
    fn opencode_question_live_pending_and_answered() {
        let Some(home) = dirs::home_dir() else {
            eprintln!("无主目录，跳过");
            return;
        };
        let db = home
            .join(".local")
            .join("share")
            .join("opencode")
            .join("opencode.db");
        if !db.exists() {
            eprintln!("opencode.db 不存在（{}），跳过", db.display());
            return;
        }
        eprintln!(
            "实机验证：请在本机 opencode 会话中触发一次 question 工具调用，\
             然后在答题前后各观察一次本用例的轮询输出（当前仅打印 DB 里 question part 的状态分布，\
             供人工比对；自动断言待实机跑通后补）"
        );
        // 只读探查：打印全部 question part 的状态分布（人工核对待决窗口是否出现非终态）
        let Some(conn) = crate::monitor::sqlite::open_readonly_with_timeout(&db) else {
            eprintln!("DB 不可读，跳过");
            return;
        };
        let Ok(mut stmt) = conn.prepare("SELECT session_id, data FROM part") else {
            eprintln!("part 表不可查，跳过");
            return;
        };
        let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        else {
            return;
        };
        let mut pending_seen = false;
        for (sid, data) in rows.flatten() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) else {
                continue;
            };
            if !pending_question_part(&v) {
                continue;
            }
            let status = v
                .pointer("/state/status")
                .and_then(|s| s.as_str())
                .unwrap_or_default();
            pending_seen = true;
            eprintln!("实机取证：session={sid} 存在**待决** question part（status={status}）");
        }
        eprintln!(
            "本轮扫描：{}",
            if pending_seen {
                "命中待决 question part —— 判据在实机数据上可达 ✓"
            } else {
                "未命中待决 question part（此刻无 opencode 问答在等；请在提问窗口内重跑）"
            }
        );
    }

    /// D1 验收②：真实库**副本**冒烟——2.x 会话出卡 + 1.x 历史会话仍可读。
    ///
    /// 跑法（须指向三件套副本，绝不查活库）：
    /// `MAM_OC_SMOKE_DB=<副本路径> cargo test --lib opencode2_live_smoke -- --ignored --nocapture`
    ///
    /// 断言口径（对副本库跑**纯查询**，只读连接）：
    /// ① `Schema::detect` 判 v2；② 库内每条 v2 会话都能在给定进程集下走出卡片
    /// （旧路径下这些查询 `no such table` 全空——本用例即防该回归）；
    /// ③ 抽样 1.x 时代的会话行同样可取到角色/文本（历史可见）。
    #[test]
    #[ignore = "实机冒烟：需 MAM_OC_SMOKE_DB 指向真实库三件套副本（只读）"]
    fn opencode2_live_smoke_real_db_copy() {
        let Ok(path) = std::env::var("MAM_OC_SMOKE_DB") else {
            eprintln!("未设 MAM_OC_SMOKE_DB，跳过");
            return;
        };
        let db = std::path::PathBuf::from(&path);
        if !db.exists() {
            eprintln!("副本不存在（{path}），跳过");
            return;
        }
        let Some(conn) = crate::monitor::sqlite::open_readonly_with_timeout(&db) else {
            eprintln!("DB 不可读，跳过");
            return;
        };
        let schema = Schema::detect(&conn);
        assert!(schema.is_v2, "真实 2.x 库须判为 v2 schema");
        eprintln!("schema 判定：v2（表 {}）", schema.session_table());

        // 逐会话取「角色/文本/尾部信号」三件（不依赖进程匹配，纯读路径冒烟）
        let rows: Vec<(String, String)> = conn
            .prepare("SELECT id, version FROM session_v2 ORDER BY time_updated DESC")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        let (mut n_v1, mut n_v2, mut ok) = (0, 0, 0);
        for (sid, ver) in &rows {
            let (role, _text, _err) = get_last_message_info_v2(&conn, sid, false);
            assert!(
                role.is_some(),
                "{sid} 须取到末条消息角色（旧路径 no such table）"
            );
            let tail = get_session_tail_v2(&conn, sid).expect("须取到末条消息");
            let _ = tail_signal_v2(&tail);
            if ver.starts_with("1.") {
                n_v1 += 1;
            } else {
                n_v2 += 1;
            }
            ok += 1;
        }
        eprintln!("副本冒烟：共 {ok} 条会话全数可读（2.x {n_v2} 条 / 1.x 历史 {n_v1} 条）");
        assert!(ok > 0, "副本内须至少有一条会话");
        assert!(n_v1 > 0, "1.x 历史会话须仍可读（迁移投影可见性）");
    }
}
