// Kimi Code 会话解析 — session_index.jsonl 定位 + wire.jsonl 状态判定
//
// 数据布局（官方文档 configuration/data-locations + 本机实测）：
//   $KIMI_CODE_HOME（默认 ~/.kimi-code，可用环境变量重定向；早期版本为 ~/.kimi）
//   ├── session_index.jsonl      每行一个 {sessionId, sessionDir, workDir}
//   └── sessions/<workDirKey>/<sessionId>/
//       ├── state.json           {title, isCustomTitle, createdAt, updatedAt, ...}
//       └── agents/main/wire.jsonl  事件流（按 "type" 字段判别，time 为 epoch 毫秒）
//
// 会话定位：以 session_index.jsonl 的 workDir 与进程 cwd 归一化匹配（workDirKey 的
// slug+sha256 不可逆算，索引是唯一稳定映射）；每个进程取 mtime 最新的会话（一进程一卡）。
//
// 状态判定：扫 wire.jsonl 尾部取最新一条有效信号（见 entry_status，只出颜色）。
// **R03-6（2026-11-27，情形 B）**：回合结束证据对 Kimi **恒为 `Unknown`**——真实
// wire 的四类回合边界条目（turn.prompt / turn.steer / turn.cancel / turn.ended）
// 无法稳定提供 `turnId`（普查：turn.prompt 194/207 缺失、turn.steer 15/15 缺失、
// turn.cancel 14/14 缺失），没有回合身份就只能靠行序猜归属 → 复审 B1–B4 四个反例
// 证明必错。故删除全部行序归属逻辑，Kimi 自动接力整体停用（显式 send/jump 不受影响）。
// 兜底按文件 60s 内是否有改动（与既有工具 file_recently_modified 同语义）。

use super::cwd::normalize_cwd_for_match;
use super::git::get_github_url;
use super::jsonl::read_recent_lines;
use super::project::project_name_from_path;
use super::session_scan::SessionFileScan;
use crate::adapter::AgentProcess;
use crate::monitor::subagents::report_anchor_near_last;
use crate::session::{jump_supported_for, AgentType, Session, SessionStatus};
use log::{debug, info};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const RECENT_LINES: usize = 500;

/// 串行化 `KIMI_CODE_HOME` 环境变量切换：它是**进程级**量，并行测试线程共享，必须互斥。
///
/// **Task 13 起从本文件 `mod tests` 提到模块级 `pub(crate)`**：`services::usage::collectors::kimi`
/// 的采集器用例（按任务书用 `KIMI_CODE_HOME` 指向 tempdir）与这里的解析器用例落在**同一个
/// lib 测试二进制**里并行执行，各自持一把**私有**锁等于没锁——实测第一次跑就复现：
/// 用例 A 的 `collect()` 读到用例 B 的 fixture（`output` 合计 30 而非 1020）。
/// 两处共用同一把锁后，env 的「设置 → 采集 → 清理」才是确定性的。
#[cfg(test)]
pub(crate) static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Kimi Code 数据根目录：KIMI_CODE_HOME 环境变量优先，否则 ~/.kimi-code
pub(crate) fn kimi_home() -> PathBuf {
    kimi_home_with(&dirs::home_dir().unwrap_or_default())
}

/// kimi_home 的可注入版本：env 优先，否则在给定用户目录下取 .kimi-code。
/// skill_dir_for_tool 等接收 home_dir 参数的入口用它，保持与其他工具一致的注入语义
pub(crate) fn kimi_home_with(user_home: &Path) -> PathBuf {
    if let Ok(h) = std::env::var("KIMI_CODE_HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    user_home.join(".kimi-code")
}

/// 选定的 Kimi 数据根：session_index.jsonl 所在的 home 与 sessions/ 目录必须同源，
/// 否则会出现"sessions 取自 A、索引取自 B"的混搭（原 legacy 回退断裂的根源）。
/// M3 Task 7 起供 remote::content 复用（pub(crate)：同一 crate 的内容读取层）
/// Clone：monitor::subagents::kimi 会话级缓存闭包需按值多次传递（2026-10-08 子 agent chip）
#[derive(Clone)]
pub(crate) struct KimiDataRoot {
    pub(crate) home: PathBuf,
    pub(crate) sessions: PathBuf,
}

/// 数据根选择规则（纯函数便于测试）：
/// 1. KIMI_CODE_HOME 显式设置时以其为准，sessions 缺失即整体不可用（不回落 legacy）；
/// 2. 否则优先 ~/.kimi-code/sessions；
/// 3. 主目录不存在时回退早期版本 ~/.kimi（home 与 sessions 一起切到 legacy 根）
///
/// M3 Task 7 起 pub(crate)：remote::content 复用同一根判定，禁止内容层复刻路径推导逻辑
pub(crate) fn resolve_data_root(env_home: Option<&str>, user_home: &Path) -> Option<KimiDataRoot> {
    if let Some(h) = env_home.filter(|h| !h.is_empty()) {
        let home = PathBuf::from(h);
        let sessions = home.join("sessions");
        return sessions.exists().then_some(KimiDataRoot { home, sessions });
    }
    let primary_home = user_home.join(".kimi-code");
    let primary_sessions = primary_home.join("sessions");
    if primary_sessions.exists() {
        return Some(KimiDataRoot {
            home: primary_home,
            sessions: primary_sessions,
        });
    }
    let legacy_home = user_home.join(".kimi");
    let legacy_sessions = legacy_home.join("sessions");
    legacy_sessions.exists().then_some(KimiDataRoot {
        home: legacy_home,
        sessions: legacy_sessions,
    })
}

/// pub(crate)：monitor::subagents::kimi 复用数据根判定单点，不内联第二份 env/home 逻辑
pub(crate) fn kimi_data_root() -> Option<KimiDataRoot> {
    let env_home = std::env::var("KIMI_CODE_HOME").ok();
    resolve_data_root(env_home.as_deref(), &dirs::home_dir().unwrap_or_default())
}

/// session_index.jsonl 条目（字段名以官方文档为准；alias 容忍 snake_case 变体）。
/// M3 Task 7 起 pub(crate)（remote::content 复用索引定位）
#[derive(Deserialize)]
pub(crate) struct KimiIndexEntry {
    #[serde(rename = "sessionId", alias = "session_id")]
    pub(crate) session_id: String,
    #[serde(rename = "sessionDir", alias = "session_dir")]
    pub(crate) session_dir: String,
    #[serde(rename = "workDir", alias = "work_dir")]
    pub(crate) work_dir: String,
}

/// 索引解析后的会话（wire.jsonl 按 mtime 倒序排列，匹配时取最新）
struct IndexedSession {
    session_id: String,
    work_dir: String,
    session_dir: PathBuf,
    wire_mtime: SystemTime,
}

/// state.json 元数据（字段缺失容忍）
#[derive(Deserialize)]
struct KimiState {
    title: Option<String>,
    /// 实测 kimi CLI 写 int 毫秒时间戳（2026-09 样本全量）；旧版本可能为 ISO 字符串。
    /// 曾声明 Option<String>：int 形态类型不匹配 → 整个 state.json 反序列化失败 →
    /// title 兜底 "session_"（kimi id 统一前缀），标题匹配跳转因此失效（2026-09-09 事故）
    #[serde(rename = "updatedAt")]
    updated_at: Option<serde_json::Value>,
}

/// updatedAt 双形态（int 毫秒 / ISO 字符串）转显示字符串；其他形态 None
/// （仅影响 last_activity_at 兜底显示，不影响 title 提取）
fn updated_at_to_string(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Number(n) => n.as_i64().map(ms_to_iso),
        serde_json::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// wire.jsonl 条目（按 type 判别，各形态字段缺失容忍）
#[derive(Deserialize)]
struct KimiWireEntry {
    #[serde(rename = "type")]
    etype: Option<String>,
    time: Option<i64>,
    /// turn.prompt / turn.steer：用户输入 [{type:"text", text}]
    input: Option<Vec<KimiTextPart>>,
    /// context.append_message：{role, content, toolCalls}
    message: Option<KimiMessage>,
    /// context.append_loop_event：{type, part, finishReason, ...}（结构随事件变化，用 Value 挖取）
    event: Option<serde_json::Value>,
    // **R03-6（情形 B）删除 `reason` 字段**：`turn.ended.reason` 唯一消费者是回合
    // 结束证据（分段归属），该机制已整体停用。serde 默认忽略未知字段，因此真实
    // wire 上的 `reason`（含 R03-4 处理过的数字/对象等漂移形态）照旧不会导致整行
    // 解码失败——颜色语义不受影响。
}

#[derive(Deserialize)]
struct KimiTextPart {
    text: Option<String>,
}

#[derive(Deserialize)]
struct KimiMessage {
    role: Option<String>,
    content: Option<Vec<KimiTextPart>>,
    #[serde(rename = "toolCalls")]
    tool_calls: Option<Vec<serde_json::Value>>,
}

/// 扫描 session_index.jsonl 匹配运行中的 Kimi 进程
pub fn get_kimi_sessions(processes: &[AgentProcess]) -> Vec<Session> {
    let mut sessions = Vec::new();
    if processes.is_empty() {
        return sessions;
    }
    let Some(root) = kimi_data_root() else {
        debug!("Kimi: data root (sessions + index) not found, skipping");
        return sessions;
    };

    let raw_entries = parse_session_index(&root);
    if raw_entries.is_empty() {
        debug!("Kimi: session_index.jsonl missing or empty");
        return sessions;
    }

    let has_valid_cwd = |p: &AgentProcess| {
        p.cwd
            .as_ref()
            .map(|c| !normalize_cwd_for_match(&c.to_string_lossy()).is_empty())
            .unwrap_or(false)
    };
    // 候选预过滤：无"无 cwd 进程"时只 stat workDir 命中的条目（索引只增不减，
    // 全量 stat 会随历史会话数线性放大）；有回退进程时保留全部候选供 Phase 2 挑最新
    let cwd_set: HashSet<String> = processes
        .iter()
        .filter(|p| has_valid_cwd(p))
        .filter_map(|p| p.cwd.as_ref())
        .map(|c| normalize_cwd_for_match(&c.to_string_lossy()))
        .collect();
    let has_fallback_processes = processes.iter().any(|p| !has_valid_cwd(p));

    let mut index: Vec<IndexedSession> = raw_entries
        .iter()
        .filter(|e| {
            has_fallback_processes || cwd_set.contains(&normalize_cwd_for_match(&e.work_dir))
        })
        .filter_map(|e| stat_index_entry(&root, e))
        .collect();
    index.sort_by_key(|s| std::cmp::Reverse(s.wire_mtime));

    let mut matched: HashSet<usize> = HashSet::new();

    // Phase 1: 按 cwd 精确匹配——每个进程一张卡，取该 workDir 下 mtime 最新的会话
    for process in processes {
        let Some(cwd) = &process.cwd else { continue };
        let normalized = normalize_cwd_for_match(&cwd.to_string_lossy());
        if normalized.is_empty() {
            continue;
        }
        for (idx, entry) in index.iter().enumerate() {
            if matched.contains(&idx) {
                continue;
            }
            if normalize_cwd_for_match(&entry.work_dir) != normalized {
                continue;
            }
            if let Some(session) = parse_kimi_session(entry, process) {
                sessions.push(session);
                matched.insert(idx);
                break; // 每进程只取最新一个
            }
        }
    }

    // Phase 2: 无有效 cwd 的进程回退到最新未匹配会话（与 codex 解析器同策略）
    for process in processes {
        if has_valid_cwd(process) {
            continue;
        }
        for (idx, entry) in index.iter().enumerate() {
            if matched.contains(&idx) {
                continue;
            }
            if let Some(session) = parse_kimi_session(entry, process) {
                sessions.push(session);
                matched.insert(idx);
                break;
            }
        }
    }

    info!(
        "Kimi: {} sessions from {} processes",
        sessions.len(),
        processes.len()
    );
    sessions
}

/// 解析 session_index.jsonl 原始条目（纯解析，不触碰 wire 文件；
/// stat 延迟到候选过滤之后，避免每轮轮询 stat 全部历史会话）。
/// M3 Task 7 起 pub(crate)（remote::content 复用）
pub(crate) fn parse_session_index(root: &KimiDataRoot) -> Vec<KimiIndexEntry> {
    let index_path = root.home.join("session_index.jsonl");
    match fs::read_to_string(&index_path) {
        Ok(content) => content
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 为索引条目补充 wire mtime（含越界校验）；sessionDir 越界或 wire 缺失返回 None
fn stat_index_entry(root: &KimiDataRoot, entry: &KimiIndexEntry) -> Option<IndexedSession> {
    let session_dir = resolve_session_dir(root, &entry.session_dir);
    // 信任边界：sessionDir 只允许落在 sessions 根之下，越界（含 ../ 逃逸、
    // 指向任意绝对路径）的索引行跳过——与"损坏行跳过"同语义，不误报
    if !session_dir.starts_with(&root.sessions) {
        debug!(
            "Kimi: sessionDir outside sessions root, skipping: {}",
            session_dir.display()
        );
        return None;
    }
    let wire = session_dir.join("agents").join("main").join("wire.jsonl");
    let wire_mtime = fs::metadata(&wire).and_then(|m| m.modified()).ok()?;
    Some(IndexedSession {
        session_id: entry.session_id.clone(),
        work_dir: entry.work_dir.clone(),
        session_dir,
        wire_mtime,
    })
}

/// sessionDir 可能是绝对路径，也可能相对 sessions/ 或数据根目录。
/// M3 Task 7 起 pub(crate)（remote::content 复用）
pub(crate) fn resolve_session_dir(root: &KimiDataRoot, session_dir: &str) -> PathBuf {
    let p = PathBuf::from(session_dir);
    if p.is_absolute() {
        return p;
    }
    let in_sessions = root.sessions.join(&p);
    if in_sessions.exists() {
        return in_sessions;
    }
    root.home.join(&p)
}

/// wire.jsonl 内容摘要（L2 缓存产物）：状态/消息/角色/时间戳全部由文件内容决定
struct KimiWireDigest {
    status: Option<SessionStatus>,
    /// **R03-6（情形 B）：Kimi 的回合结束证据恒为 `Unknown`。**
    ///
    /// 字段保留（而不是删掉）是为了让「本工具停用自动接力」在数据结构上显式可见：
    /// 会话模型里的 `turn_termination` 必须被赋一个值，而 Kimi 唯一诚实的值是
    /// 「无证据」。判据依据见文件头注释与 `task-3-report-r6.md` 第一/二节。
    turn_termination: crate::session::TurnTermination,
    last_message: Option<String>,
    last_role: Option<String>,
    last_ts: Option<i64>,
}

/// L2 摘要缓存（monitor::session_scan）：kimi 为进程界定有界扫描（索引 + 候选预过滤），
/// L1+L2 已足够（见 session_scan 模块文档）
const KIMI_WIRE_SCAN: SessionFileScan = SessionFileScan::new("kimi-wire");

/// 解析单个 Kimi 会话：state.json 元数据 + wire.jsonl 尾部状态（摘要缓存 + 时间叠加现算）
fn parse_kimi_session(entry: &IndexedSession, process: &AgentProcess) -> Option<Session> {
    let wire = entry
        .session_dir
        .join("agents")
        .join("main")
        .join("wire.jsonl");
    if !wire.exists() {
        return None;
    }

    let digest = KIMI_WIRE_SCAN.parse(&wire, read_kimi_wire_digest);
    let d = digest.as_ref();

    // 时间叠加每次现算（L2 契约）：60s 新鲜度参与状态兜底，不能进缓存
    let file_recently_modified = wire
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| SystemTime::now().duration_since(m).ok())
        .map(|dur| dur.as_millis() < crate::monitor::app_status::CONTENT_FRESH_KIMI_MS as u128)
        .unwrap_or(false);

    let state: Option<KimiState> = fs::read_to_string(entry.session_dir.join("state.json"))
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok());

    let status = d.status.clone().unwrap_or(if file_recently_modified {
        SessionStatus::Processing
    } else {
        SessionStatus::Waiting
    });

    let title = state
        .as_ref()
        .and_then(|s| s.title.clone())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| entry.session_id.chars().take(8).collect());
    let last_activity_at = d
        .last_ts
        .map(ms_to_iso)
        .or_else(|| {
            state
                .as_ref()
                .and_then(|s| s.updated_at.as_ref())
                .and_then(updated_at_to_string)
        })
        .unwrap_or_else(|| "Unknown".to_string());

    // #151 回报打标（时间关联，全工具化）：仅绿会话且末条非空才付锚收集成本。
    // kimi 锚 = agents/<dir>/wire.jsonl 的 mtime（原始活动毫秒，不走 collect 视图
    // ——90s 活跃窗滞后会漏掉「刚完成」的子代理）；父侧 = d.last_ts（既有毫秒）
    let last_message_subagent_report =
        matches!(status, SessionStatus::Idle | SessionStatus::Finished)
            && d.last_message.as_deref().is_some_and(|m| !m.is_empty())
            && d.last_ts.is_some_and(|last_ms| {
                crate::monitor::subagents::kimi::wire_activity_anchors(&entry.session_id)
                    .iter()
                    .any(|&anchor| report_anchor_near_last(anchor, last_ms))
            });

    Some(Session {
        id: entry.session_id.clone(),
        agent_type: AgentType::Kimi,
        project_name: project_name_from_path(&entry.work_dir),
        project_path: entry.work_dir.clone(),
        git_branch: None,
        github_url: get_github_url(&entry.work_dir),
        status,
        // R03-2：证据与状态同源（`d.status` 为 None 时状态走时间兜底，证据保持
        // `Unknown`——时间兜底不能证明回合结束）
        turn_termination: d.turn_termination,
        last_message: d.last_message.clone(),
        last_message_role: d.last_role.clone(),
        last_message_subagent_report,
        flap_from_subagent_activity: false,
        last_activity_at,
        pid: process.pid,
        cpu_usage: process.cpu_usage,
        active_subagent_count: 0,
        form: process.form,
        jump_supported: jump_supported_for(process.form),
        unread: false, // 扫描出的活跃卡默认非未读；未读卡由 adapter 层合并
        unread_turned_green_at_ms: None,
        dsh_instance_id: None,
        dsh_subagent: None,
        pending_object_id: None,
        status_uncertain: None,
        status_reason: None,
        title: Some(title),
    })
}

/// 读 wire.jsonl 内容摘要（尾读 500 行倒扫；截断随摘要缓存）
fn read_kimi_wire_digest(wire: &Path) -> KimiWireDigest {
    let recent = read_recent_lines(wire, RECENT_LINES);

    let mut status: Option<SessionStatus> = None;
    let mut last_message: Option<String> = None;
    let mut last_role: Option<String> = None;
    let mut last_ts: Option<i64> = None;

    for line in recent.iter().rev() {
        let Ok(wire_entry) = serde_json::from_str::<KimiWireEntry>(line) else {
            continue;
        };
        if last_ts.is_none() {
            last_ts = wire_entry.time;
        }
        if last_message.is_none() {
            if let Some((text, role)) = entry_text(&wire_entry) {
                last_message = Some(text);
                last_role = Some(role);
            }
        }
        if status.is_none() {
            if let Some(st) = entry_status(&wire_entry) {
                status = Some(st);
            }
        }
        if status.is_some() && last_message.is_some() && last_ts.is_some() {
            break;
        }
    }

    // **R03-6（情形 B）：Kimi 的回合结束证据恒为 `Unknown`**——不再扫描、不再按
    // 行序做任何归属推断。理由（真实 wire 普查，见报告第一节）：
    // `turn.prompt` 207 条里 194 条没有 `turnId`、`turn.steer` 15/15 无、`turn.cancel`
    // 14/14 无；没有回合身份就只能靠行序猜。R03-4/R03-5 在这条路线上先后产生
    // 「猜太紧（11/14 停用）」与「猜不准（B1–B4 四个反例）」两类缺陷，说明它不是
    // 可修补的实现细节而是路线错误。故整体停用：Kimi 不再有任何可放行的终态证据，
    // 自动接力永不启动；颜色（[`entry_status`]）与显式 send/jump 完全不受影响。
    let turn_termination = crate::session::TurnTermination::Unknown;

    let last_message = last_message.map(|m| {
        if m.chars().count() > 100 {
            format!("{}...", m.chars().take(100).collect::<String>())
        } else {
            m
        }
    });

    KimiWireDigest {
        status,
        turn_termination,
        last_message,
        last_role,
        last_ts,
    }
}

/// 条目的「状态」信号（R03-4：**只出颜色，不出完成证据**）。
///
/// 颜色纪律（与历史行为逐条一致）：`turn.ended` 映射 Idle（答完等输入）、
/// `turn.cancel` 映射 Waiting、assistant 纯文本映射 Idle……颜色语义由本函数独占。
///
/// **R03-6（情形 B）**：函数体**零改动**（颜色语义不变）；本函数不再与任何
/// 「完成证据扫描」并列——Kimi 的 `turn_termination` 恒为 `Unknown`，颜色是这条
/// 工具唯一对外的事实。assistant 纯文本回复只是中间产物，不产生完成证据。
fn entry_status(e: &KimiWireEntry) -> Option<SessionStatus> {
    use SessionStatus::*;
    let signal = match e.etype.as_deref()? {
        // 压缩进行中（未见 complete/cancel 即停在 begin）
        "full_compaction.begin" => Compacting,
        // 压缩已完成/取消：压缩点本身不是状态信号，继续前扫
        "full_compaction.complete"
        | "full_compaction.cancel"
        | "context.apply_compaction"
        | "micro_compaction.apply" => return None,
        "context.append_loop_event" => {
            let event = e.event.as_ref()?;
            match event.get("type")?.as_str()? {
                // 工具执行中 / LLM 步进中 → 处理中
                "tool.call" | "step.begin" => Processing,
                "content.part" => match event.pointer("/part/type").and_then(|t| t.as_str()) {
                    Some("think") => Thinking,
                    Some("text") => Processing, // 回复流式输出中
                    _ => return None,
                },
                "step.end" => {
                    // finishReason=tool_use：本步以工具调用结束，后续还有步骤 → Processing
                    // end_turn：轮次边界，继续前扫找轮次级信号
                    if event.get("finishReason").and_then(|r| r.as_str()) == Some("tool_use") {
                        Processing
                    } else {
                        return None;
                    }
                }
                // 工具刚返回、等下一步决策：非终态信号，继续前扫
                "tool.result" => return None,
                _ => return None,
            }
        }
        // 用户刚提交输入，Agent 开始工作
        "turn.prompt" | "turn.steer" => Thinking,
        // 用户打断，回到输入态（取消事实归 turn.ended 的 reason 承载）
        "turn.cancel" => Waiting,
        // 一轮结束：与 Claude 解析器对齐（assistant 纯文本完成 → Idle），
        // 不再映射 Waiting——旧映射导致每轮正常回答结束都亮红灯（实测反馈问题 4）。
        // 真实 v0.39.x 轮尾序列为 … → content.part → step.end(end_turn) → turn.ended →
        // token_counting.turn_recorded；turn.ended(reason=completed) 即「答完待输入」。
        // usage.record 不映射：它先于流式输出出现，映射会让轮次进行中瞬态误标
        // （闪一下）；只产生 usage.record 的旧版本轮尾将保持 Processing，属已知旧版限制。
        "turn.ended" => Idle,
        // 真正的「等待用户批准/回答提问」信号（实机 wire.jsonl 取证）：
        // kind=approval（工具审批）/ kind=question（向用户提问）→ 红灯
        "interaction.request" => Waiting,
        // 用户已处理（批准/回答/拒绝）：恢复执行
        "interaction.resolved" => Processing,
        // LLM 请求在飞
        "llm.request" => Processing,
        // 权限放行后继续执行
        "permission.record_approval_result" => Processing,
        // 目标模式轮次进行中
        "goal.create" | "goal.update" => Processing,
        "context.append_message" => {
            let msg = e.message.as_ref()?;
            match msg.role.as_deref() {
                // **合成系统提醒不映射状态**（2026-10-06 用户实机 bug 修复）：kimi 会在
                // turn.ended 之后追加 `<system-reminder> …` 形态的 role=user 消息（打断
                // 回合收尾/plan 提示等——工具自己注入的上下文，不是用户敲输入）。旧实现
                // 落到 user → Thinking，且它比 turn.ended 更新 → Idle 信号被永久压住，
                // 会话卡 busy（用户实机：空闲发消息被误入排队）。真实用户输入有
                // turn.prompt/turn.steer 信号在（Time 上必然晚于任何 reminder 追加），
                // 过滤不掉真信号。
                Some("user") => {
                    let is_reminder = msg
                        .content
                        .as_ref()
                        .and_then(|c| c.iter().find_map(|p| p.text.as_deref()))
                        .is_some_and(|t| t.trim_start().starts_with("<system-reminder>"));
                    if is_reminder {
                        return None;
                    } else {
                        Thinking
                    }
                }
                Some("assistant") => {
                    if msg.tool_calls.as_ref().is_some_and(|t| !t.is_empty()) {
                        Processing // 带工具调用的 assistant 消息 → 工具将执行
                    } else {
                        // **R03-3（Blocker 2）：assistant 纯文本尾不再晋升 `Completed`。**
                        // 文本只是中间产物（同一回合内可多次出现），无法证明「同轮成功
                        // 收尾」；完成声明只由 `turn.ended(reason=completed)` 承载。
                        // 颜色仍是 Idle（监控面不变），证据为 `Unknown`（自动接力停用）。
                        Idle
                    }
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(signal)
}

/// 提取条目中的可展示文本（用于 last_message 预览），返回 (文本, 角色)
fn entry_text(e: &KimiWireEntry) -> Option<(String, String)> {
    match e.etype.as_deref()? {
        "context.append_loop_event" => {
            let event = e.event.as_ref()?;
            if event.get("type")?.as_str()? == "content.part" {
                let part = event.get("part")?;
                if part.get("type")?.as_str()? == "text" {
                    let text = part.get("text")?.as_str()?;
                    if !text.is_empty() {
                        return Some((text.to_string(), "assistant".to_string()));
                    }
                }
            }
            None
        }
        "turn.prompt" | "turn.steer" => {
            let text = e.input.as_ref()?.iter().find_map(|p| p.text.clone())?;
            if !text.is_empty() {
                Some((text, "user".to_string()))
            } else {
                None
            }
        }
        "context.append_message" => {
            let msg = e.message.as_ref()?;
            let role = msg.role.clone().unwrap_or_else(|| "user".to_string());
            let text = msg.content.as_ref()?.iter().find_map(|p| p.text.clone())?;
            if !text.is_empty() {
                Some((text, role))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// 毫秒时间戳 → ISO 8601 字符串（与 opencode 解析器同格式）
fn ms_to_iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_else(|| "Unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::ProcessForm;

    fn fake_process(pid: u32, cwd: &str) -> AgentProcess {
        AgentProcess {
            pid,
            cpu_usage: 0.0,
            cwd: Some(PathBuf::from(cwd)),
            form: ProcessForm::Cli,
            exe: None,
        }
    }

    /// 索引行构造：sessionDir 在 Windows 临时目录下含反斜杠（如 C:\Users\...），
    /// 必须经 serde_json 转义——format! 手拼会产生 \U 等非法 JSON 转义，
    /// 整行被 parse_session_index 静默丢弃，导致 Windows 上测试全挂
    fn index_line(session_id: &str, session_dir: &Path, work_dir: &str) -> String {
        serde_json::json!({
            "sessionId": session_id,
            "sessionDir": session_dir.to_string_lossy(),
            "workDir": work_dir,
        })
        .to_string()
    }

    /// 在临时目录构造一个 Kimi 会话（session_index.jsonl + wire.jsonl），返回 (home, 期望 workDir)
    fn fixture_session(home: &Path, work_dir: &str, wire_lines: &[&str]) -> (PathBuf, String) {
        let sessions = home.join("sessions");
        let session_dir = sessions
            .join("wd_demo_0123456789ab")
            .join("session_11111111-1111-1111-1111-111111111111");
        fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        fs::write(
            session_dir.join("state.json"),
            r#"{"title":"Demo Session","createdAt":1754000000000,"updatedAt":1754000060000}"#,
        )
        .unwrap();
        fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            wire_lines.join("\n"),
        )
        .unwrap();
        fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                index_line(
                    "11111111-1111-1111-1111-111111111111",
                    &session_dir,
                    work_dir
                )
            ),
        )
        .unwrap();
        (session_dir, work_dir.to_string())
    }

    /// 串行化 KIMI_CODE_HOME 环境变量切换：见模块级 `HOME_LOCK`（两处共用同一把锁）
    fn run_with_home<T>(home: &Path, f: impl FnOnce() -> T) -> T {
        let _guard = HOME_LOCK.lock().unwrap();
        std::env::set_var("KIMI_CODE_HOME", home);
        let result = f();
        std::env::remove_var("KIMI_CODE_HOME");
        result
    }

    #[test]
    fn no_kimi_home_means_no_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("missing-kimi-home");
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, "/work")]));
        assert!(sessions.is_empty());
    }

    #[test]
    fn legacy_kimi_home_uses_same_root_for_index_and_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let user_home = tmp.path().join("user");
        // 仅有早期版本 ~/.kimi 布局（无 ~/.kimi-code、无 env）
        let legacy = user_home.join(".kimi");
        let session_dir = legacy
            .join("sessions")
            .join("wd_demo_0123456789ab")
            .join("session_11111111-1111-1111-1111-111111111111");
        fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
        )
        .unwrap();
        fs::write(
            legacy.join("session_index.jsonl"),
            format!(
                "{}\n",
                index_line(
                    "11111111-1111-1111-1111-111111111111",
                    &session_dir,
                    "/work/demo"
                )
            ),
        )
        .unwrap();

        let root = resolve_data_root(None, &user_home).expect("仅有 ~/.kimi 时应选中 legacy 根");
        assert_eq!(root.home, legacy);
        assert_eq!(root.sessions, legacy.join("sessions"));
        // 索引必须与 sessions 同根读取（修复前固定从 ~/.kimi-code 读 → 永远为空）
        let raw = parse_session_index(&root);
        assert_eq!(raw.len(), 1);
        let index: Vec<_> = raw
            .iter()
            .filter_map(|e| stat_index_entry(&root, e))
            .collect();
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].session_id, "11111111-1111-1111-1111-111111111111");
    }

    #[test]
    fn primary_kimi_code_home_wins_over_legacy() {
        let tmp = tempfile::tempdir().unwrap();
        let user_home = tmp.path().join("user");
        fs::create_dir_all(user_home.join(".kimi-code").join("sessions")).unwrap();
        fs::create_dir_all(user_home.join(".kimi").join("sessions")).unwrap();
        let root = resolve_data_root(None, &user_home).expect("主目录存在时应选中 ~/.kimi-code");
        assert_eq!(root.home, user_home.join(".kimi-code"));
    }

    #[test]
    fn env_home_without_sessions_disables_kimi_entirely() {
        let tmp = tempfile::tempdir().unwrap();
        let user_home = tmp.path().join("user");
        // env 显式重定向后以 env 为准：其 sessions 缺失即整体不可用，不回落 legacy
        //（避免 sessions 取自 ~/.kimi 而索引取自 env 的混搭状态）
        fs::create_dir_all(user_home.join(".kimi").join("sessions")).unwrap();
        let missing = tmp.path().join("missing").to_string_lossy().to_string();
        assert!(resolve_data_root(Some(&missing), &user_home).is_none());
    }

    #[test]
    fn no_processes_means_no_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = run_with_home(tmp.path(), || get_kimi_sessions(&[]));
        assert!(sessions.is_empty());
    }

    /// **合成系统提醒不得钉死 busy**（2026-10-06 用户实机 bug 回归锁）：kimi 在
    /// turn.ended 之后追加 `<system-reminder> …`（role=user）——工具自注入的上下文，
    /// 不是用户输入。旧实现映射 Thinking 且比 turn.ended 更新 → Idle 永久被压住 →
    /// 空闲会话发消息被误判 busy 入队。真实序列取自 2026-10-06 11:07:40 用户 wire
    /// （turn.cancel → turn.ended → reminder 追加 → prompt.aborted）。
    #[test]
    fn system_reminder_after_turn_end_keeps_idle() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"origin":{"kind":"user"},"time":1782300900000}"#,
                r#"{"type":"turn.cancel","time":1782300901000}"#,
                r#"{"type":"turn.ended","turnId":2,"reason":"cancelled","durationMs":100,"time":1782300901500}"#,
                r#"{"type":"context.append_message","message":{"role":"user","content":[{"type":"text","text":"<system-reminder> The previous turn was interrupted by the user before completion; any partial output shown above is incomplete. The user's next message continues the conversation. </system-reminder>"}]},"time":1782300902000}"#,
                r#"{"type":"prompt.aborted","time":1782300902500}"#,
            ],
        );
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(4243, &work_dir)])
        });
        assert_eq!(sessions.len(), 1);
        // 倒扫穿过 reminder（不映射）命中 turn.ended → Idle（旧实现此处为 Thinking）
        assert_eq!(sessions[0].status, SessionStatus::Idle);
    }

    /// 真实用户输入（非 reminder 的 role=user）仍映射 Thinking——过滤不得误伤真信号。
    #[test]
    fn real_user_message_still_maps_thinking() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.ended","turnId":1,"reason":"completed","durationMs":500,"time":1782300900000}"#,
                r#"{"type":"context.append_message","message":{"role":"user","content":[{"type":"text","text":"继续"}]},"time":1782300901000}"#,
            ],
        );
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(4244, &work_dir)])
        });
        assert_eq!(sessions[0].status, SessionStatus::Thinking);
    }

    #[test]
    fn turn_prompt_last_means_thinking() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"metadata","protocol_version":"1.4","created_at":1782300834489}"#,
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"帮我写个函数"}],"origin":{"kind":"user"},"time":1782300900000}"#,
            ],
        );
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(4242, &work_dir)])
        });
        assert_eq!(sessions.len(), 1);
        let s = &sessions[0];
        assert_eq!(s.agent_type, AgentType::Kimi);
        assert_eq!(s.pid, 4242);
        assert_eq!(s.status, SessionStatus::Thinking);
        assert_eq!(s.project_name, "demo");
        assert_eq!(s.title.as_deref(), Some("Demo Session"));
        assert_eq!(s.last_message.as_deref(), Some("帮我写个函数"));
        assert_eq!(s.last_message_role.as_deref(), Some("user"));
        // 跳转支持随平台矩阵（Windows/macOS CLI 可跳，Linux 不支持，
        // 与 jump_supported_for 一致；PR #27 曾在此无条件断言 true 导致 Linux CI 红）
        if cfg!(any(target_os = "macos", windows)) {
            assert!(s.jump_supported);
        } else {
            assert!(!s.jump_supported);
        }
    }

    #[test]
    fn usage_record_alone_keeps_processing() {
        // 旧版已知限制：旧版本轮尾只产生 usage.record（无 turn.ended）。因
        // usage.record 在 v0.39.x 先于流式输出出现、映射它会让轮次进行中瞬态
        // 误标 Waiting，故不再映射——旧版轮尾将保持 Processing（见 entry_status）。
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"done!"}},"time":1782300905000}"#,
                r#"{"type":"usage.record","model":"m","usage":{"output":1},"time":1782300906000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].status, SessionStatus::Processing);
        assert_eq!(sessions[0].last_message.as_deref(), Some("done!"));
        assert_eq!(sessions[0].last_message_role.as_deref(), Some("assistant"));
    }

    #[test]
    fn turn_ended_after_streaming_means_idle() {
        // 回归（真机 v0.39.x 实录）：轮尾序列 usage.record 出现在流式输出之前，
        // 终止事件是 turn.ended。turn.ended 映射 Idle（与 Claude「assistant 纯文本
        // 完成 → Idle」对齐）——映射 Waiting 会让每轮正常答完都亮红灯（实测反馈问题 4）。
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.begin"},"time":1782300901000}"#,
                r#"{"type":"llm.request","model":"m","time":1782300902000}"#,
                r#"{"type":"usage.record","model":"m","usage":{"output":1},"time":1782300903000}"#,
                r#"{"type":"token_counting.measured","time":1782300904000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"done!"}},"time":1782300905000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"end_turn"},"time":1782300906000}"#,
                r#"{"type":"turn.ended","time":1782300907000}"#,
                r#"{"type":"token_counting.turn_recorded","time":1782300908000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].status, SessionStatus::Idle);
        assert_eq!(sessions[0].last_message.as_deref(), Some("done!"));
    }

    #[test]
    fn interaction_request_means_waiting_and_resolved_recovers() {
        // 真正的审批红灯信号（真机 wire.jsonl 实录）：tool.call 之后 interaction.request
        // （kind=approval/question）挂起等待用户；interaction.resolved 后恢复执行。
        // turn.ended(completed) 不再构成红灯——回答完直接 Idle。
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c1","name":"Bash"},"time":1782300901000}"#,
                r#"{"type":"interaction.request","kind":"approval","toolCallId":"c1","time":1782300902000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].status, SessionStatus::Waiting);

        // 用户批准后：interaction.resolved 是最新信号 → Processing
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"c1","name":"Bash"},"time":1782300901000}"#,
                r#"{"type":"interaction.request","kind":"approval","toolCallId":"c1","time":1782300902000}"#,
                r#"{"type":"interaction.resolved","time":1782300903000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].status, SessionStatus::Processing);
    }

    #[test]
    fn errored_turn_end_means_idle() {
        // step.end(finishReason=error) 后随 turn.ended（无 reason）：异常轮次结束也是
        // 「答完等输入」——红灯只留给 interaction.request（审批/提问挂起）。
        // **R03-3（Blocker 2）**：颜色断言不变（Idle），但完成证据绝不是 `Completed`。
        // **R03-5（分段归属）**：段内最近一步是 error，而宿主没有给 `completed` 声明
        // → 无法归因 → `Unknown`（R03-4 曾判 `Failed`；本轮按任务书判据表收敛到
        // Unknown——`Failed` 只保留在「宿主 completed ∧ 段内 error 步」这种自相矛盾
        // 的可归因形态）。两者都不放行自动接力，差异只在日志原因码。
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.begin"},"time":1782300901000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300902000}"#,
                r#"{"type":"turn.ended","time":1782300903000}"#,
                r#"{"type":"token_counting.turn_recorded","time":1782300904000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].status, SessionStatus::Idle);
        assert_eq!(
            sessions[0].turn_termination,
            crate::session::TurnTermination::Unknown,
            "段内 error 步 + 无 completed 声明 → 无法归因（绝不 Completed）"
        );
    }

    /// **R03-6（情形 B，原 `turn_termination_kimi_error_turn_end_is_failed_not_completed`）**：
    /// 段内 error 步 + 宿主 `completed` 声明两档都只能是 `Unknown`——行序归属机制已
    /// 整体删除，Kimi 没有任何可放行的终态证据。颜色两档都仍是 Idle（语义不变）。
    #[test]
    fn r03r6_kimi_error_step_turn_end_is_unknown() {
        use crate::session::TurnTermination;
        let run_case = |tag: &str, errored: bool| {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join(format!("kimi-home-r03r6-failed-{tag}"));
            fs::create_dir_all(&home).unwrap();
            let mut lines = vec![
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.begin"},"time":1782300901000}"#,
            ];
            if errored {
                lines.push(
                    r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300902000}"#,
                );
            } else {
                lines.push(
                    r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"end_turn"},"time":1782300902000}"#,
                );
            }
            lines.push(r#"{"type":"turn.ended","reason":"completed","time":1782300903000}"#);
            let (_, work_dir) = fixture_session(&home, "/work/demo", &lines);
            let sessions = run_with_home(&home, || {
                get_kimi_sessions(&[fake_process(7111, &work_dir)])
            });
            assert_eq!(sessions.len(), 1);
            (sessions[0].status.clone(), sessions[0].turn_termination)
        };

        let (status_err, termination_err) = run_case("err", true);
        assert_eq!(
            status_err,
            SessionStatus::Idle,
            "前提：颜色语义不变（错误收尾也是 Idle）"
        );
        assert_eq!(
            termination_err,
            TurnTermination::Unknown,
            "情形 B：段内 error 步 + completed 声明 → 无回合身份 → Unknown（不判 Failed/Completed）"
        );

        let (status_ok, termination_ok) = run_case("ok", false);
        assert_eq!(status_ok, SessionStatus::Idle);
        assert_eq!(
            termination_ok,
            TurnTermination::Unknown,
            "情形 B：干净步尾 + completed 声明同样 Unknown（Kimi 整体停用自动接力）"
        );
    }

    /// **R03-3（Blocker 2）**：kimi 错误收尾的会话零自动出站（端到端到队列判据的
    /// 纯函数面：`Failed` 不属于 `NaturalComplete`）。
    ///
    /// 队列集成用例见 `inject::queue::tests::r03r3_*`（真实 wire 夹具 → 队列场景）。
    #[test]
    fn kimi_error_turn_end_is_not_completed_for_relay() {
        use crate::inject::queue::{natural_terminal_evidence, NaturalTerminal};
        use crate::session::TurnTermination;
        // 颜色是 Idle（监控结论），证据是 Failed（宿主错误收尾）→ 判据必须拒绝接力
        assert_eq!(
            natural_terminal_evidence(&SessionStatus::Idle, Some(false), TurnTermination::Failed),
            NaturalTerminal::Undeterminable,
            "Failed 收尾不得被自动接力当成自然终态"
        );
    }

    #[test]
    fn tool_call_in_flight_means_processing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"run tests"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"tool.call","toolCallId":"Bash_1","name":"Bash"},"time":1782300901000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions[0].status, SessionStatus::Processing);
    }

    #[test]
    fn step_end_with_tool_use_means_processing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"tool_use"},"time":1782300901000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions[0].status, SessionStatus::Processing);
    }

    #[test]
    fn think_part_means_thinking() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"think","think":"reasoning"}},"time":1782300901000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions[0].status, SessionStatus::Thinking);
    }

    #[test]
    fn turn_cancel_means_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"go"}],"time":1782300900000}"#,
                r#"{"type":"turn.cancel","time":1782300901000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions[0].status, SessionStatus::Waiting);
    }

    #[test]
    fn compaction_begin_means_compacting() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"go"}],"time":1782300900000}"#,
                r#"{"type":"full_compaction.begin","source":"manual","time":1782300901000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions[0].status, SessionStatus::Compacting);
    }

    #[test]
    fn compaction_complete_falls_through_to_idle() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.ended","time":1782300900000}"#,
                r#"{"type":"full_compaction.complete","time":1782300901000}"#,
            ],
        );
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        // full_compaction.complete 不是状态信号，继续前扫到 turn.ended → Idle
        assert_eq!(sessions[0].status, SessionStatus::Idle);
    }

    #[test]
    fn non_matching_cwd_produces_no_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, _) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
            ],
        );
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(1, "/other/project")])
        });
        assert!(sessions.is_empty());
    }

    #[test]
    fn malformed_index_lines_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
            ],
        );
        // 追加一行损坏数据，解析应容忍
        fs::write(
            home.join("session_index.jsonl"),
            format!(
                "not json\n{}\n",
                index_line(
                    "11111111-1111-1111-1111-111111111111",
                    &home.join("sessions/wd_demo_0123456789ab/session_11111111-1111-1111-1111-111111111111"),
                    &work_dir
                )
            ),
        )
        .unwrap();
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        assert_eq!(sessions.len(), 1);
    }

    #[test]
    fn empty_wire_falls_back_to_file_age() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(&home, "/work/demo", &[]);
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, &work_dir)]));
        // 空 wire 无信号：文件刚写入（<60s）→ Processing
        assert_eq!(sessions[0].status, SessionStatus::Processing);
        assert_eq!(sessions[0].last_message, None);
        assert_eq!(
            sessions[0].title.as_deref(),
            Some("Demo Session"),
            "state.json 标题可用"
        );
        // 空 wire → last_ts=None → last_activity_at 走 state.json updatedAt 兜底
        //（夹具为 int 毫秒形态，锁 updated_at_to_string 的 Number 分支）
        assert_eq!(sessions[0].last_activity_at, ms_to_iso(1754000060000));
    }

    #[test]
    fn multibyte_session_id_title_falls_back_by_chars() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        // 手工构造无 state.json 的会话，迫使标题回退到 id 前缀
        let session_dir = home
            .join("sessions")
            .join("wd_demo_0123456789ab")
            .join("session_会话🔥id-1234567890");
        fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
        )
        .unwrap();
        fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                index_line("会话🔥id-1234567890", &session_dir, "/work/demo")
            ),
        )
        .unwrap();
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(1, "/work/demo")])
        });
        assert_eq!(sessions.len(), 1);
        // 标题按字符（非字节）取前 8 位：会 话 🔥 i d - 1 2
        assert_eq!(sessions[0].title.as_deref(), Some("会话🔥id-12"));
    }

    /// 2026-09-09 事故回归锁：真实 kimi CLI 的 state.json updatedAt 是 int 毫秒时间戳，
    /// 曾因声明 Option<String> 整体反序列化失败 → title 兜底 "session_" → 双开跳转失效
    #[test]
    fn parse_kimi_session_reads_title_with_int_updated_at() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp
            .path()
            .join("session_44554114-366e-4c61-9a57-733a3f3b79d0");
        fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        // 真实形态：updatedAt 为 int（ms 时间戳）
        fs::write(
            session_dir.join("state.json"),
            r#"{"id":"session_44554114","version":2,"cwd":"C:/x","createdAt":1788851359520,"updatedAt":1788851359520,"archived":false,"title":"（0）使用技能【ratingdog-report】，下载【贵州铁路投资集团有限责任公司】的 YY评级报告"}"#,
        )
        .unwrap();
        fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1788851359000}"#,
        )
        .unwrap();
        let entry = IndexedSession {
            session_id: "session_44554114-366e-4c61-9a57-733a3f3b79d0".to_string(),
            work_dir: "C:/Users/bunny/Desktop/贵州铁路投资集团有限责任公司".to_string(),
            session_dir: session_dir.clone(),
            wire_mtime: SystemTime::now(),
        };
        let session = parse_kimi_session(&entry, &fake_process(1, "C:/x")).unwrap();
        // 修复前红：title 兜底 "session_"（id 前 8 字符）
        assert_eq!(
            session.title.as_deref(),
            Some("（0）使用技能【ratingdog-report】，下载【贵州铁路投资集团有限责任公司】的 YY评级报告")
        );
    }

    /// updatedAt 双形态：ISO 字符串（旧版本/夹具假设形态）必须继续可用
    #[test]
    fn parse_kimi_session_tolerates_string_updated_at() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp
            .path()
            .join("session_22222222-2222-2222-2222-222222222222");
        fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        fs::write(
            session_dir.join("state.json"),
            r#"{"title":"Legacy String","updatedAt":"2026-08-01T00:01:00.000Z"}"#,
        )
        .unwrap();
        // wire 条目不带 time（KimiWireEntry.time 为 Option）→ last_ts=None，
        // 迫使 last_activity_at 走 state.json updatedAt 兜底
        fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}]}"#,
        )
        .unwrap();
        let entry = IndexedSession {
            session_id: "session_22222222-2222-2222-2222-222222222222".to_string(),
            work_dir: "/work".to_string(),
            session_dir,
            wire_mtime: SystemTime::now(),
        };
        let session = parse_kimi_session(&entry, &fake_process(1, "/work")).unwrap();
        assert_eq!(session.title.as_deref(), Some("Legacy String"));
        // 字符串形态 updatedAt 原样透传（锁 updated_at_to_string 的 String 分支）
        assert_eq!(session.last_activity_at, "2026-08-01T00:01:00.000Z");
    }

    #[test]
    fn out_of_root_absolute_sessiondir_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(home.join("sessions")).unwrap();
        // wire 放在数据根之外的目录，模拟被污染/越界的索引行
        let outside = tmp.path().join("outside").join("session_evil");
        fs::create_dir_all(outside.join("agents").join("main")).unwrap();
        fs::write(
            outside.join("agents").join("main").join("wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
        )
        .unwrap();
        fs::write(
            home.join("session_index.jsonl"),
            format!("{}\n", index_line("evil-1111", &outside, "/work/demo")),
        )
        .unwrap();
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(1, "/work/demo")])
        });
        assert!(
            sessions.is_empty(),
            "越界 sessionDir 应被跳过，实际得到 {:?}",
            sessions.iter().map(|s| s.id.clone()).collect::<Vec<_>>()
        );
    }

    /// 构造多会话布局：两个 workDir 各一个会话（wire 写入有先后，后者 mtime 更新）
    fn write_two_sessions(home: &Path, first: &str, second: &str) {
        let s1 = home
            .join("sessions")
            .join("wd_demo_0123456789ab")
            .join(first);
        fs::create_dir_all(s1.join("agents").join("main")).unwrap();
        fs::write(
            s1.join("agents").join("main").join("wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"one"}],"time":1782300900000}"#,
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(15));
        let s2 = home
            .join("sessions")
            .join("wd_other_0123456789ab")
            .join(second);
        fs::create_dir_all(s2.join("agents").join("main")).unwrap();
        fs::write(
            s2.join("agents").join("main").join("wire.jsonl"),
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"two"}],"time":1782300901000}"#,
        )
        .unwrap();
        fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n{}\n",
                index_line(first.trim_start_matches("session_"), &s1, "/work/demo"),
                index_line(second.trim_start_matches("session_"), &s2, "/work/other"),
            ),
        )
        .unwrap();
    }

    #[test]
    fn only_entries_matching_process_cwd_surface() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        write_two_sessions(&home, "session_aaaaaaaa-1111", "session_bbbbbbbb-2222");
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(1, "/work/demo")])
        });
        assert_eq!(sessions.len(), 1, "只应出现 cwd 匹配 workDir 的会话");
        assert!(sessions[0].id.starts_with("aaaaaaaa"));
    }

    #[test]
    fn no_cwd_process_gets_newest_unmatched_session() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        write_two_sessions(&home, "session_aaaaaaaa-1111", "session_bbbbbbbb-2222");
        // 无有效 cwd（"/" 归一化为空）的进程走 Phase 2 回退：拿 wire mtime 最新的未匹配会话
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(1, "/")]));
        assert_eq!(sessions.len(), 1);
        assert!(
            sessions[0].id.starts_with("bbbbbbbb"),
            "应取 mtime 最新的会话，实际 {}",
            sessions[0].id
        );
    }

    #[test]
    fn skill_dir_for_tool_kimi_respects_injected_home() {
        // 与其他工具 arm 一致：skill_dir_for_tool 应基于传入的 home_dir 拼路径，
        // 而不是绕过参数直接读真实 ~/.kimi-code（测试注入会失效）
        let _guard = HOME_LOCK.lock().unwrap();
        std::env::remove_var("KIMI_CODE_HOME");
        let dir = crate::adapter::skill_dir_for_tool("kimi", std::path::Path::new("/custom/home"))
            .expect("kimi 应返回 skill 目录");
        assert_eq!(
            dir,
            std::path::PathBuf::from("/custom/home/.kimi-code/skills")
        );
    }

    /// MCP 映射全链路：registry → KimiAdapter(mcp_format/path) → JSON 写入 ~/.kimi-code/mcp.json
    /// （官方文档格式：mcpServers 段；注意 config.toml 是 TOML 但不放 MCP）
    #[test]
    fn mcp_write_and_remove_roundtrip() {
        use crate::services::mcp::{write_mcp, McpConfig};
        use std::collections::BTreeMap;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        run_with_home(&home, || {
            let config = McpConfig {
                command: "npx".to_string(),
                args: vec!["-y".to_string(), "demo-server".to_string()],
                env: BTreeMap::new(),
            };
            write_mcp("kimi", "demo", &config).unwrap();
            let mcp_json = home.join("mcp.json");
            let value: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&mcp_json).unwrap()).unwrap();
            assert_eq!(value["mcpServers"]["demo"]["command"], "npx");
            assert_eq!(value["mcpServers"]["demo"]["args"][0], "-y");

            crate::services::mcp::remove_mcp("kimi", "demo").unwrap();
            let value: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&mcp_json).unwrap()).unwrap();
            assert!(
                value["mcpServers"]["demo"].is_null(),
                "移除后 mcpServers 段不应再含该服务器"
            );
        });
    }

    // ==== #151 回报打标（时间关联，全工具化）：parse_kimi_session 内联打标直测 ====
    // 注入缝：打标调 wire_activity_anchors → kimi_data_root()（KIMI_CODE_HOME 优先）
    // ——沿用本模块 run_with_home + HOME_LOCK 既有基建，真/假两态均可注入。

    /// Kimi 打标夹具：sessions/<wd>/<sid>/agents/main/wire.jsonl（末条 assistant 纯文本
    /// → Idle + last_message 非空 + last_ts）+ agents/agent-0/wire.jsonl（mtime 即锚）
    fn report_fixture(home: &Path, sid: &str, last_ts_ms: i64) -> PathBuf {
        let session_dir = home.join("sessions").join("wd-1").join(sid);
        std::fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        std::fs::create_dir_all(session_dir.join("agents").join("agent-0")).unwrap();
        // main wire 末条 = assistant 纯文本（倒扫即得 Idle + last_message + last_ts）
        std::fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            format!(
                r#"{{"type":"turn.prompt","input":[{{"type":"text","text":"hi"}}],"time":{}}}
{{"type":"context.append_message","message":{{"role":"assistant","content":[{{"type":"text","text":"回报完成"}}]}},"time":{}}}
"#,
                last_ts_ms - 60_000,
                last_ts_ms
            ),
        )
        .unwrap();
        std::fs::write(
            session_dir
                .join("agents")
                .join("agent-0")
                .join("wire.jsonl"),
            "{}\n",
        )
        .unwrap();
        std::fs::create_dir_all(home).unwrap();
        std::fs::write(
            home.join("session_index.jsonl"),
            format!("{}\n", index_line(sid, &session_dir, "/work/demo")),
        )
        .unwrap();
        session_dir
    }

    /// 子 wire mtime 距父末条（d.last_ts）窗内 → 打标 true
    #[test]
    fn kimi_report_flag_true_when_wire_mtime_within_window() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("khome");
        let now = chrono::Utc::now().timestamp_millis();
        let sid = "session_51515151-1515-1515-1515-151515151515";
        let session_dir = report_fixture(&home, sid, now - 1_000);
        // 锚 = agent wire mtime，设在父末条 +500ms（skew 容差内）
        filetime::set_file_mtime(
            session_dir
                .join("agents")
                .join("agent-0")
                .join("wire.jsonl"),
            filetime::FileTime::from_unix_time(
                (now + 500) / 1000,
                (((now + 500) % 1000) * 1_000_000) as u32,
            ),
        )
        .unwrap();
        let sessions = run_with_home(&home, || {
            let entry = IndexedSession {
                session_id: sid.to_string(),
                work_dir: "/work/demo".to_string(),
                session_dir: session_dir.clone(),
                wire_mtime: std::time::SystemTime::now(),
            };
            vec![parse_kimi_session(&entry, &fake_process(1, "/work/demo")).unwrap()]
        });
        assert_eq!(
            sessions[0].status,
            SessionStatus::Idle,
            "前置：末条 assistant 纯文本 → 绿"
        );
        assert!(
            sessions[0].last_message_subagent_report,
            "子 wire mtime 距父末条 1.5s（窗内）→ 打标"
        );
    }

    /// 子 wire mtime 距父末条 10 分钟（窗外）→ false；无子 wire（仅 main）→ false
    #[test]
    fn kimi_report_flag_false_when_stale_or_no_agent_wires() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("khome");
        let now = chrono::Utc::now().timestamp_millis();
        // 窗外锚：mtime = 父末条 - 600s
        let sid_stale = "session_61616161-1616-1616-1616-161616161616";
        let dir_stale = report_fixture(&home, sid_stale, now);
        filetime::set_file_mtime(
            dir_stale.join("agents").join("agent-0").join("wire.jsonl"),
            filetime::FileTime::from_unix_time((now - 600_000) / 1000, 0),
        )
        .unwrap();
        // 无子 wire：索引里另一会话只有 main agent
        let sid_none = "session_71717171-1717-1717-1717-171717171717";
        let dir_none = report_fixture(&home, sid_none, now);
        std::fs::remove_dir_all(dir_none.join("agents").join("agent-0")).unwrap();
        let out = run_with_home(&home, || {
            [sid_stale, sid_none]
                .iter()
                .map(|sid| {
                    let dir = if *sid == sid_stale {
                        dir_stale.clone()
                    } else {
                        dir_none.clone()
                    };
                    parse_kimi_session(
                        &IndexedSession {
                            session_id: sid.to_string(),
                            work_dir: "/work/demo".to_string(),
                            session_dir: dir,
                            wire_mtime: std::time::SystemTime::now(),
                        },
                        &fake_process(1, "/work/demo"),
                    )
                    .unwrap()
                })
                .collect::<Vec<_>>()
        });
        assert!(
            !out[0].last_message_subagent_report,
            "10 分钟前的 wire 活动（窗外）→ false"
        );
        assert!(
            !out[1].last_message_subagent_report,
            "无子 wire（仅 main）→ false"
        );
    }

    // ===== R03-2（2026-11-27）→ R03-6（情形 B）：回合结束证据 =====
    //
    // **R03-6 起 Kimi 的证据恒为 `Unknown`**：四类回合边界条目无法稳定提供 `turnId`
    // （普查见报告第一节），行序归属整体删除。下面三段全部只锁**颜色语义不变**，
    // 证据一律断言 `Unknown`——本组用例的存在意义从「证明证据正确」变成
    // 「证明停用后颜色逐条不变」。

    /// **R03-6（情形 B）**：`turn.ended` 的三种 reason（completed / cancelled / 缺失）
    /// 与 assistant 纯文本尾，证据**全部** `Unknown`；颜色逐条与基线一致
    /// （completed→Idle、cancelled→Idle、纯文本→Idle）。
    #[test]
    fn r03r6_kimi_all_terminations_unknown_colors_unchanged() {
        use crate::session::TurnTermination;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"done!"}},"time":1782300905000}"#,
                r#"{"type":"turn.ended","turnId":1,"reason":"completed","time":1782300906000}"#,
            ],
        );
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(7101, &work_dir)])
        });
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].status,
            SessionStatus::Idle,
            "颜色基线：turn.ended(reason=completed) → Idle（语义不变）"
        );
        assert_eq!(
            sessions[0].turn_termination,
            TurnTermination::Unknown,
            "情形 B：即使宿主明确报告 completed，Kimi 也无回合身份 → Unknown（自动接力停用）"
        );

        // 取消：颜色仍是 Idle，证据同样 Unknown（不判 Aborted）
        let home2 = tmp.path().join("kimi-home-2");
        fs::create_dir_all(&home2).unwrap();
        let (_, work_dir2) = fixture_session(
            &home2,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"turn.cancel","time":1782300901000}"#,
                r#"{"type":"turn.ended","turnId":2,"reason":"cancelled","durationMs":100,"time":1782300901500}"#,
            ],
        );
        let cancelled = run_with_home(&home2, || {
            get_kimi_sessions(&[fake_process(7102, &work_dir2)])
        });
        assert_eq!(cancelled.len(), 1);
        assert_eq!(
            cancelled[0].status,
            SessionStatus::Idle,
            "颜色基线：取消也是 Idle（监控颜色语义不得改动）"
        );
        assert_eq!(
            cancelled[0].turn_termination,
            TurnTermination::Unknown,
            "情形 B：cancelled 也不再映射 Aborted（整条证据面停用）"
        );

        // assistant 纯文本尾（无 turn.ended）→ Idle，证据 Unknown（R03-3 起即如此）
        let home3 = tmp.path().join("kimi-home-3");
        fs::create_dir_all(&home3).unwrap();
        let (_, work_dir3) = fixture_session(
            &home3,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_message","message":{"role":"assistant","content":[{"type":"text","text":"好了"}]},"time":1782300905000}"#,
            ],
        );
        let text_tail = run_with_home(&home3, || {
            get_kimi_sessions(&[fake_process(7103, &work_dir3)])
        });
        assert_eq!(text_tail.len(), 1);
        assert_eq!(
            text_tail[0].status,
            SessionStatus::Idle,
            "颜色基线：assistant 纯文本尾判 Idle（语义不变）"
        );
        assert_eq!(
            text_tail[0].turn_termination,
            TurnTermination::Unknown,
            "assistant 纯文本只是中间产物，从未是完成证据"
        );
    }

    /// **R03-6（情形 B，原 `turn_termination_kimi_error_turn_end_is_unknown`）**：
    /// 段内 `step.end(error)` + `turn.ended`（无 reason / 显式 completed）两档证据都是
    /// `Unknown`，颜色都是 Idle。`Failed` 这一档随分段归属机制一并删除。
    #[test]
    fn r03r6_kimi_error_turn_end_variants_are_all_unknown() {
        use crate::session::TurnTermination;
        let run_case = |tag: &str, ended_line: &str| {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join(format!("kimi-home-err-{tag}"));
            fs::create_dir_all(&home).unwrap();
            let (_, work_dir) = fixture_session(
                &home,
                "/work/demo",
                &[
                    r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                    r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300902000}"#,
                    ended_line,
                ],
            );
            let sessions = run_with_home(&home, || {
                get_kimi_sessions(&[fake_process(7104, &work_dir)])
            });
            assert_eq!(sessions.len(), 1);
            (sessions[0].status.clone(), sessions[0].turn_termination)
        };

        let (status_no_reason, termination_no_reason) =
            run_case("noreason", r#"{"type":"turn.ended","time":1782300903000}"#);
        assert_eq!(
            status_no_reason,
            SessionStatus::Idle,
            "前提：无 reason 的 turn.ended 仍映射 Idle（颜色语义不变）"
        );
        assert_eq!(
            termination_no_reason,
            TurnTermination::Unknown,
            "情形 B：段内 error 步 ∧ 无 completed 声明 → Unknown"
        );

        // 显式 reason=completed 同样 Unknown（不再有「可归因的 Failed」这一档）
        let (status_completed, termination_completed) = run_case(
            "completed",
            r#"{"type":"turn.ended","reason":"completed","time":1782300903000}"#,
        );
        assert_eq!(status_completed, SessionStatus::Idle);
        assert_eq!(
            termination_completed,
            TurnTermination::Unknown,
            "情形 B：宿主 completed ∧ 段内 error → 同样 Unknown（无回合身份可归因）"
        );
    }

    // ===== R03-4/R03-5 遗留用例 → R03-6（情形 B）：全部改为「证据恒 Unknown」锁 =====
    //
    // 纪律变更（本轮）：**不再重建回合、也不再按行序归属**。真机普查证明四类边界
    // 条目无法稳定提供 `turnId`（报告第一节），所以这里保留全部历史反例/正例样本的
    // **输入形态**，但断言统一改成 `Unknown`——这些用例现在的价值是：
    // 1. 钉住「任何行序启发式复活都会当场红」（样本都是历史缺陷形态）；
    // 2. 钉住颜色语义在这些形态上逐条不变（与 `r03r6_kimi_colors_unchanged` 互补）。

    /// 解析夹具辅助：写入 wire 并把 `turn_termination` 取出来
    fn termination_of(tag: &str, lines: &[&str], pid: u32) -> crate::session::TurnTermination {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(format!("kimi-home-r03r6-legacy-{tag}"));
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(&home, "/work/demo", lines);
        let sessions = run_with_home(&home, || get_kimi_sessions(&[fake_process(pid, &work_dir)]));
        assert_eq!(sessions.len(), 1, "夹具必须解析出一张卡（{tag}）");
        sessions[0].turn_termination
    }

    /// **R03-6（情形 B）**：真实 wire 轮尾形态（夹 `agent.message.appended` /
    /// `agent.turn.ended`）**不再**判 `Completed`——分段归属已整体删除。
    ///
    /// R03-5 曾用这条样本恢复 11/14；本轮停用的正是这条路径（无回合身份 → 不可证）。
    #[test]
    fn r03r6_kimi_real_tail_bookkeeping_is_unknown() {
        use crate::session::TurnTermination;
        let got = termination_of(
            "real-tail",
            &[
                r#"{"type":"turn.prompt","agentId":"main","turnId":3,"input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.begin"},"time":1782300901000}"#,
                r#"{"type":"llm.request","time":1782300901100}"#,
                r#"{"type":"usage.record","time":1782300901200}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"done"}},"time":1782300901300}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"end_turn"},"time":1782300901400}"#,
                r#"{"type":"agent.message.appended","message":{"message":{"role":"assistant","content":[{"type":"text","text":"done"}],"toolCalls":[]}},"time":1782300901500}"#,
                r#"{"type":"agent.turn.ended","turnId":3,"outcome":"done","time":1782300901600}"#,
                r#"{"type":"turn.ended","agentId":"main","turnId":3,"reason":"completed","durationMs":1600,"time":1782300901700}"#,
                r#"{"type":"token_counting.turn_recorded","time":1782300901800}"#,
            ],
            7301,
        );
        assert_eq!(
            got,
            TurnTermination::Unknown,
            "情形 B：真实轮尾同样 Unknown（turn.prompt 缺 turnId，回合身份不可证）"
        );
    }

    /// **R03-6（情形 B）**：新轮 `turn.prompt` / `turn.steer` / `turn.cancel` 出现在旧轮
    /// `turn.ended` 之后，证据一律 `Unknown`（旧 `Completed` 不再被借用，也不再给
    /// `turn.cancel` 判 `Aborted`）。
    #[test]
    fn r03r6_kimi_new_turn_boundaries_are_unknown() {
        use crate::session::TurnTermination;
        // 旧轮 completed → 新轮 turn.prompt（新轮未结束）
        let got = termination_of(
            "newprompt",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"first"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"end_turn"},"time":1782300901000}"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300902000}"#,
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"second"}],"time":1782300903000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.begin"},"time":1782300903100}"#,
            ],
            7311,
        );
        assert_eq!(
            got,
            TurnTermination::Unknown,
            "情形 B：新轮已开始（旧 Completed 不得借用）——与停用前的结论一致"
        );

        // 旧轮 completed → 新轮 turn.steer
        let got_b = termination_of(
            "newsteer",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"first"}],"time":1782300900000}"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300902000}"#,
                r#"{"type":"turn.steer","input":[{"type":"text","text":"more"}],"time":1782300903000}"#,
            ],
            7312,
        );
        assert_eq!(
            got_b,
            TurnTermination::Unknown,
            "情形 B：turn.steer 之后同样 Unknown"
        );

        // 旧轮 completed → 新轮 prompt → cancel（停用前判 Aborted；现统一 Unknown）
        let got_c = termination_of(
            "newcancel",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"first"}],"time":1782300900000}"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300902000}"#,
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"second"}],"time":1782300903000}"#,
                r#"{"type":"turn.cancel","time":1782300904000}"#,
            ],
            7313,
        );
        assert_eq!(
            got_c,
            TurnTermination::Unknown,
            "情形 B：turn.cancel 不再映射 Aborted（整条证据面停用，零放行不受影响）"
        );
    }

    /// **R03-6（情形 B）**：段内含 `step.end` 文本但整行解码失败、以及损坏行不含
    /// `step.end` 文本的对照，两档都是 `Unknown`（不存在「可采信完成」的对照档了）。
    #[test]
    fn r03r6_kimi_undecodable_step_end_variants_are_unknown() {
        use crate::session::TurnTermination;
        // 段内唯一的步尾线索是坏行（含 error 事实）但整行 JSON 损坏
        let got = termination_of(
            "badstep",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.begin"},"time":1782300900500}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300901000,"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300903000}"#,
            ],
            7321,
        );
        assert_eq!(got, TurnTermination::Unknown, "情形 B：坏步尾行 → Unknown");

        // 对照：坏行不含 step.end 文本（停用前曾判 Completed，现同样 Unknown）
        let got_b = termination_of(
            "badbookkeeping",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"end_turn"},"time":1782300901000}"#,
                r#"{"type":"usage.record","time":1782300902000,"broken":"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300903000}"#,
            ],
            7322,
        );
        assert_eq!(
            got_b,
            TurnTermination::Unknown,
            "情形 B：无关坏行 + 干净步尾 + completed 声明 → 仍是 Unknown"
        );
    }

    /// **R03-6（情形 B）**：段内 `step.end(error)` 与 `turn.ended(completed)` 之间插
    /// 系统提醒（停用前判 `Failed`）、以及上一轮 error 步不污染本轮（停用前判
    /// `Completed`）——现在两档都是 `Unknown`。
    #[test]
    fn r03r6_kimi_interleaved_and_cross_turn_variants_are_unknown() {
        use crate::session::TurnTermination;
        // 段内 error 步 + 系统提醒 + completed 声明
        let got = termination_of(
            "interleaved",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300902000}"#,
                r#"{"type":"context.append_message","message":{"role":"user","content":[{"type":"text","text":"<system-reminder> prev turn interrupted </system-reminder>"}]},"time":1782300902500}"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300903000}"#,
            ],
            7201,
        );
        assert_eq!(
            got,
            TurnTermination::Unknown,
            "情形 B：段内 error 步 → Unknown"
        );

        // 上一轮 error 收尾 + 本轮干净 completed（停用前判 Completed）
        let got_b = termination_of(
            "prevround",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"first"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300901000}"#,
                r#"{"type":"turn.ended","reason":"error","time":1782300902000}"#,
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"second"}],"time":1782300903000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"好了"}},"time":1782300904000}"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300905000}"#,
            ],
            7202,
        );
        assert_eq!(
            got_b,
            TurnTermination::Unknown,
            "情形 B：本轮干净 completed 同样 Unknown（无回合身份可归因）"
        );
    }

    /// **R03-6（情形 B）**：`reason` 非字符串（数字/对象）→ 整行**仍不得被丢弃**
    /// （颜色继续由该条 `turn.ended` 决定为 Idle），证据 `Unknown`。
    ///
    /// R03-6 删除了 `reason` 字段：serde 忽略未知字段，所以数字/对象形态照样整行
    /// 解码成功——本用例正是这条「删除字段不改变颜色」的回归锁。
    #[test]
    fn r03r6_kimi_non_string_reason_line_still_decodes() {
        use crate::session::TurnTermination;
        // 数字形态 reason
        let got = termination_of(
            "reasonnum",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"turn.ended","reason":42,"time":1782300903000}"#,
            ],
            7203,
        );
        assert_eq!(
            got,
            TurnTermination::Unknown,
            "情形 B：非字符串 reason → Unknown"
        );

        // 行未被丢弃的证明：状态仍由该条 turn.ended 决定为 Idle
        // （若整行被丢，倒扫会命中 turn.prompt → Thinking）
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home-r03r6-reasonobj");
        fs::create_dir_all(&home).unwrap();
        let (_, work_dir) = fixture_session(
            &home,
            "/work/demo",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"turn.ended","reason":{"kind":"completed"},"time":1782300903000}"#,
            ],
        );
        let sessions = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(7204, &work_dir)])
        });
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].status,
            SessionStatus::Idle,
            "删掉 reason 字段后，非字符串 reason 的行仍必须整行解码（颜色 → Idle）"
        );
        assert_eq!(
            sessions[0].turn_termination,
            TurnTermination::Unknown,
            "对象形态 reason 同样 Unknown"
        );
    }

    /// **R03-6（情形 B）**：段内 error 步 + completed 声明 → `Unknown`，且
    /// `Unknown` 在自动接力判据下是 `Undeterminable`（零放行）。
    #[test]
    fn r03r6_kimi_interleaved_completed_is_not_natural_complete() {
        use crate::inject::queue::{natural_terminal_evidence, NaturalTerminal};
        use crate::session::TurnTermination;
        let got = termination_of(
            "interleaved-natural",
            &[
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300902000}"#,
                r#"{"type":"context.append_message","message":{"role":"user","content":[{"type":"text","text":"<system-reminder> x </system-reminder>"}]},"time":1782300902500}"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300903000}"#,
            ],
            7205,
        );
        assert_eq!(
            got,
            TurnTermination::Unknown,
            "情形 B：段内 error 步 + completed → Unknown"
        );
        assert_eq!(
            natural_terminal_evidence(&SessionStatus::Idle, Some(false), got),
            NaturalTerminal::Undeterminable,
            "Unknown 不得被自动接力当成自然终态"
        );
    }

    // ===== R03-6（情形 B）：Kimi 自动接力整体停用 =====
    //
    // 决定依据 = 真实 wire 只读普查（原始计数见 task-3-report-r6.md 第一节）：
    // 四类回合边界条目的 `turnId` 可用性**不满足**情形 A 的前提——
    //   turn.prompt 207 条中 194 条缺失 turnId（只有 13 条带数字）；
    //   turn.steer 15/15 缺失；turn.cancel 14/14 缺失；
    //   只有 turn.ended 17/17 带数字 turnId。
    // 没有回合身份就只能靠**行序**猜归属，R03-5 的 B1–B4 四个反例证明这条路线在
    // 「猜不准 / 猜太紧 / 截断后猜错」之间打转。按任务书规则（任一缺失即情形 B）：
    // 删除全部行序归属逻辑，`turn_termination` 对 Kimi **恒为 `Unknown`**。
    // 颜色语义（`entry_status`）与显式 send/jump 都不受影响。

    /// R03-6 反例样本集：`(标签, wire 行)` B1–B4（B3 两个变体）。
    ///
    /// 这些是复审在内存复算验证过的四个反例；`r03r6_kimi_blockers_matrix`
    /// 与 `r03r6_kimi_colors_unchanged` 共用同一份样本，保证「只改终止证据、
    /// 不改颜色」在**同一输入**上被钉死。
    fn r03r6_samples() -> Vec<(&'static str, Vec<String>)> {
        let lines = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // B1：旧轮 ended(completed) → **无法解码的**新 turn.prompt → 合法 assistant 纯文本
        let b1 = lines(&[
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"first"}],"time":1782300900000}"#,
            r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"end_turn"},"time":1782300901000}"#,
            r#"{"type":"turn.ended","reason":"completed","time":1782300902000}"#,
            // 整行损坏，但原始文本含 turn.prompt：新回合已开始的唯一线索不可读
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"second"}],"time":1782300903000"#,
            r#"{"type":"context.append_message","message":{"role":"assistant","content":[{"type":"text","text":"好的"}]},"time":1782300904000}"#,
        ]);
        // B2：prompt → 损坏的 step.end(error) → **可读的** step.end(tool_use) → ended(completed)
        let b2 = lines(&[
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
            r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300901000"#,
            r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"tool_use"},"time":1782300902000}"#,
            r#"{"type":"turn.ended","reason":"completed","time":1782300903000}"#,
        ]);
        // B3a：prompt(7) → error 步 → steer(7) → ended(7, completed)
        let b3_steer = lines(&[
            r#"{"type":"turn.prompt","agentId":"main","turnId":7,"input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
            r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300901000}"#,
            r#"{"type":"turn.steer","agentId":"main","input":[{"type":"text","text":"more"}],"time":1782300902000}"#,
            r#"{"type":"turn.ended","agentId":"main","turnId":7,"reason":"completed","time":1782300903000}"#,
        ]);
        // B3b：prompt(7) → error 步 → 同轮第二条 prompt(7) → ended(7, completed)
        let b3_prompt = lines(&[
            r#"{"type":"turn.prompt","agentId":"main","turnId":7,"input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
            r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300901000}"#,
            r#"{"type":"turn.prompt","agentId":"main","turnId":7,"input":[{"type":"text","text":"again"}],"time":1782300902000}"#,
            r#"{"type":"turn.ended","agentId":"main","turnId":7,"reason":"completed","time":1782300903000}"#,
        ]);
        // B4：prompt → error 步 → 499 条记账 → ended(completed)；尾 500 行窗把错误步挤出
        let mut b4 = vec![
            r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#.to_string(),
            r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300901000}"#.to_string(),
        ];
        for i in 0..499i64 {
            b4.push(format!(
                r#"{{"type":"usage.record","seq":{i},"time":{}}}"#,
                1782300902000i64 + i
            ));
        }
        b4.push(r#"{"type":"turn.ended","reason":"completed","time":1782300910000}"#.to_string());
        assert_eq!(
            b4.len(),
            502,
            "B4 前置：502 行 → 尾窗 500 行必须截掉前 2 行"
        );
        vec![
            ("B1", b1),
            ("B2", b2),
            ("B3-steer", b3_steer),
            ("B3-prompt", b3_prompt),
            ("B4", b4),
        ]
    }

    /// R03-6 夹具：把 wire 行写进临时数据根，走**真实生产解析路径**取 (颜色, 证据)。
    fn r03r6_card(
        tag: &str,
        wire: &str,
        pid: u32,
    ) -> (SessionStatus, crate::session::TurnTermination) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(format!("kimi-home-r03r6-{tag}"));
        let session_dir = home
            .join("sessions")
            .join("wd_demo_r03r6")
            .join("session_66666666-6666-6666-6666-666666666666");
        fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        fs::write(
            session_dir.join("state.json"),
            r#"{"title":"R03R6","createdAt":1754000000000,"updatedAt":1754000060000}"#,
        )
        .unwrap();
        fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            wire,
        )
        .unwrap();
        fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                index_line(
                    "66666666-6666-6666-6666-666666666666",
                    &session_dir,
                    "/work/demo"
                )
            ),
        )
        .unwrap();
        let out = run_with_home(&home, || {
            get_kimi_sessions(&[fake_process(pid, "/work/demo")])
        });
        assert_eq!(out.len(), 1, "夹具必须解析出一张卡（{tag}）");
        (out[0].status.clone(), out[0].turn_termination)
    }

    /// **R03-6 必做测试 ①：B1–B4 反例矩阵 → 一律 `Unknown`。**
    ///
    /// 情形 B 下本断言恒真，但它锁住的是**纪律**：任何「凭行序补回合身份」的实现
    /// 复活（哪怕只给某一个反例放行）都会当场红。行序归属的三种失败模式分别由
    /// B1（坏边界被跳过）、B2（命中可读步就提前返回）、B3（steer/同轮 prompt 被
    /// 当切段点）、B4（尾窗截断后信号丢失）覆盖。
    #[test]
    fn r03r6_kimi_blockers_matrix() {
        use crate::session::TurnTermination;
        for (tag, wire) in r03r6_samples() {
            let (_status, termination) = r03r6_card(tag, &wire.join("\n"), 7600);
            assert_eq!(
                termination,
                TurnTermination::Unknown,
                "{tag}: Kimi 无可靠回合身份（turnId 缺失）→ 证据恒 Unknown，绝不 Completed/Failed/Aborted"
            );
        }
    }

    /// **R03-6 必做测试 ③：B1–B4 四组样本的颜色与基线一致（固定期望值）。**
    ///
    /// 基线值取 R03-6 之前的 `entry_status`（本轮 `git diff` 证明函数体零改动）：
    /// B1 尾是 assistant 纯文本 → `Idle`；B2–B4 尾是 `turn.ended` → `Idle`。
    /// 本用例只证明「删掉的是终止证据，颜色语义逐条不变」；若有人为了停用接力而
    /// 顺手把颜色改红/改黄，这里立刻红。
    #[test]
    fn r03r6_kimi_colors_unchanged() {
        let expected = [
            ("B1", SessionStatus::Idle),
            ("B2", SessionStatus::Idle),
            ("B3-steer", SessionStatus::Idle),
            ("B3-prompt", SessionStatus::Idle),
            ("B4", SessionStatus::Idle),
        ];
        for ((tag, wire), (exp_tag, exp_status)) in r03r6_samples().into_iter().zip(expected) {
            assert_eq!(tag, exp_tag, "样本顺序必须与固定期望表一致");
            let (status, _termination) = r03r6_card(tag, &wire.join("\n"), 7601);
            assert_eq!(
                status, exp_status,
                "{tag}: 颜色必须与基线一致（只改终止证据，不改颜色语义）"
            );
        }
    }
}
