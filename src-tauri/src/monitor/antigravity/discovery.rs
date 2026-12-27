//! Antigravity 双根摘要库、轻量 transcript 扫描、父子聚合与崩溃恢复（S01、S02、S09）。
//!
//! 严格落实 `AGENTS.md` 会话扫描预算契约：
//! - L1 零进程零解析：`live_hosts.is_empty()` 直接早退；
//! - L2 `SessionFileScan` 内容缓存：纯内容摘要进缓存，时间衰减每轮现算；
//! - L3 24h stat 预过滤：先 `stat` 文件 `mtime`，超窗且无缓存命中且无活进程回退需求时直接跳过；
//! - 只读打开真实摘要库 `conversation_summaries.db`（`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`），
//!   缺库/损坏不创建不崩溃并记录诊断日志；
//! - **绝不**读取或依赖 `~/.tuvis/tuvis.db` 用量账本。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(test)]
use rusqlite::Connection;

use crate::monitor::antigravity::statusline::StatusLineFrame;
use crate::monitor::hooks::HookEvent;
use crate::monitor::session_scan::{fresh_within, SessionFileScan};
use crate::session::ProcessForm;

/// 实证摘要 SQLite 文件名（见 P0 报告 U1 / MAC-16）。
pub const SUMMARY_DB_FILENAME: &str = "conversation_summaries.db";

/// 供 HashMap / HashSet 使用的可哈希宿主形态枚举（不改动 `session::ProcessForm`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostForm {
    App,
    Cli,
}

impl From<ProcessForm> for HostForm {
    fn from(form: ProcessForm) -> Self {
        match form {
            ProcessForm::App => Self::App,
            ProcessForm::Cli => Self::Cli,
        }
    }
}

impl HostForm {
    pub fn to_process_form(self) -> ProcessForm {
        match self {
            Self::App => ProcessForm::App,
            Self::Cli => ProcessForm::Cli,
        }
    }
}

/// 逻辑会话身份：`(form, generation, root_conversation_id)`。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogicalSessionKey {
    pub form: HostForm,
    pub generation: u64,
    pub root_conversation_id: String,
}

/// 活着的宿主进程锚点。
#[derive(Debug, Clone, PartialEq)]
pub struct LiveHost {
    pub pid: u32,
    pub generation: u64,
    pub form: ProcessForm,
    pub cwd: Option<PathBuf>,
}

/// 摘要库中的单条会话记录（只读提取自 `conversation_summaries`，不依赖用量账本）。
#[derive(Debug, Clone, PartialEq)]
pub struct SummaryRecord {
    pub form: ProcessForm,
    pub conversation_id: String,
    /// 对应 `parent_conversation_id`；缺失表示根会话或旧版本未上报父级，严禁按目录或时间猜父级。
    pub root_conversation_id: Option<String>,
    pub title: Option<String>,
    pub project_path: Option<String>,
    /// 对应 `status`（如 `CASCADE_RUN_STATUS_IDLE` / `CASCADE_RUN_STATUS_RUNNING`）。
    pub run_state: Option<String>,
    pub not_fully_idle: Option<bool>,
    pub killed: Option<bool>,
    pub app_data_dir: Option<String>,
    pub artifact_count: Option<u64>,
    pub updated_at: Option<i64>,
    /// 最近一轮的正式用户输入。旧版摘要表可能没有该列。
    pub last_user_input_ts: Option<i64>,
}

/// 只缓存纯内容，不缓存相对时效、代际筛选和最终灯色。
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct TranscriptDigest {
    /// 最近一次完整的用户输入（步骤号、时间）。后续助手内容不覆盖回合边界。
    pub last_user: Option<(u64, i64)>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub message: Option<(String, String)>,
    pub step: Option<super::current::Step>,
}

/// 双根聚合后的发现结果（供组合判态引擎消费）。
#[derive(Debug, Clone)]
pub struct DiscoveredSession {
    pub(crate) digest: TranscriptDigest,
    pub(crate) child_evidence: Vec<(String, ChildEvidence)>,
    pub key: LogicalSessionKey,
    pub pid: u32,
    pub form: ProcessForm,
    pub project_path: String,
    pub title: Option<String>,
    pub summary: Option<SummaryRecord>,
    pub active_subagent_count: usize,
    pub has_running_subagent: bool,
    pub hooks: Vec<HookEvent>,
    pub statusline: Option<StatusLineFrame>,
    pub last_evidence_ts: i64,
}

/// 发现输入（纯数据，便于隔离临时目录单元测试）。
#[derive(Debug, Clone, Default)]
pub struct DiscoveryInput {
    pub live_hosts: Vec<LiveHost>,
    pub summaries: Vec<SummaryRecord>,
    pub hooks: Vec<(ProcessForm, u64, HookEvent)>,
    pub statuslines: Vec<(u64, StatusLineFrame)>,
}

/// Antigravity 双数据根目录：App (`~/.gemini/antigravity`) 与 CLI (`~/.gemini/antigravity-cli`)。
pub fn data_roots(home: &Path) -> [(ProcessForm, PathBuf); 2] {
    let gemini = home.join(".gemini");
    [
        (ProcessForm::App, gemini.join("antigravity")),
        (ProcessForm::Cli, gemini.join("antigravity-cli")),
    ]
}

/// 从双根目录只读加载 `conversation_summaries.db` 摘要记录（绝不读取 `~/.tuvis/tuvis.db` 用量账本）。
pub fn load_dual_root_summaries(home: &Path) -> Vec<SummaryRecord> {
    let mut out = Vec::new();
    for (form, root) in data_roots(home) {
        let db_path = root.join(SUMMARY_DB_FILENAME);
        out.extend(read_summary_db_readonly(form, &db_path));
    }
    out
}

/// transcript 文件扫描 L2 缓存实例（命名空间隔离）。
pub(crate) const TRANSCRIPT_SCAN: [SessionFileScan; 2] = [
    SessionFileScan::new("antigravity-app-transcript"),
    SessionFileScan::new("antigravity-cli-transcript"),
];

/// 解析 `workspace_uris`（可能是 JSON 数组或单 URI/路径字符串），提取首个项目路径。
pub(super) fn extract_project_path_from_workspace_uris(raw: Option<String>) -> Option<String> {
    let text = raw?.trim().to_string();
    if text.is_empty() {
        return None;
    }
    let first = if text.starts_with('[') {
        serde_json::from_str::<Vec<String>>(&text)
            .ok()
            .and_then(|mut arr| {
                if arr.is_empty() {
                    None
                } else {
                    Some(arr.remove(0))
                }
            })
            .unwrap_or_default()
    } else {
        text
    };
    let trimmed = first.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains("://") {
        return Some(trimmed.to_owned());
    }
    // 由本机 URL 规则解码空格、中文和 Windows 盘符；不能简单剥前缀，
    // 也不接受带远程主机、查询或片段的 URI 作为本机预览根。
    let uri = reqwest::Url::parse(trimmed).ok()?;
    if uri.scheme() != "file"
        || uri.host_str().is_some_and(|host| host != "localhost")
        || uri.query().is_some()
        || uri.fragment().is_some()
    {
        return None;
    }
    let path = uri.to_file_path().ok()?;
    path.to_str()
        .filter(|s| !s.contains('\0'))
        .map(str::to_owned)
}

pub use super::summary::read_summary_db_readonly;

/// 只补充已关联卡片的主文件，避免递归打开历史、分块、副本或用户产物。
/// 先检查 mtime 再解析，过窗只复用已有缓存。
pub(crate) fn metadata_with(
    scan: &SessionFileScan,
    path: &Path,
    now: SystemTime,
    parse: impl FnOnce(&Path) -> Option<TranscriptDigest>,
) -> Option<TranscriptDigest> {
    let modified = path.metadata().ok()?.modified().ok()?;
    let value = if fresh_within(modified, now) {
        scan.parse_checked_identity(path, parse)?
    } else {
        scan.peek(path)?
    };
    value.as_ref().clone()
}

/// 两份摘要库会镜像同一历史。未知目录没有独立建卡资格，不能按库位置猜端。
fn summary_origin(rec: &SummaryRecord) -> Option<ProcessForm> {
    match crate::monitor::hook_listener::antigravity_form(rec.app_data_dir.as_deref()?)? {
        "app" => Some(ProcessForm::App),
        "cli" => Some(ProcessForm::Cli),
        _ => None,
    }
}

pub(super) fn summary_state_is_running(rec: &SummaryRecord) -> bool {
    if rec.killed == Some(true) {
        return false;
    }
    let state_running = rec.run_state.as_deref().is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "running" | "working" | "tool_use" | "run_state_running" | "cascade_run_status_running"
        )
    });
    state_running || rec.not_fully_idle == Some(true)
}

pub(super) fn summary_state_is_explicitly_idle_or_killed(rec: &SummaryRecord) -> bool {
    if rec.killed == Some(true) {
        return true;
    }
    let state_idle = rec.run_state.as_deref().is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "idle" | "cascade_run_status_idle" | "run_state_idle"
        )
    });
    state_idle && rec.not_fully_idle != Some(true)
}

fn hook_is_active_subagent_event(ev: &HookEvent) -> bool {
    match ev.event.as_str() {
        "Stop" => ev.fully_idle == Some(false),
        "SessionStart" | "PreInvocation" | "PostInvocation" | "PreToolUse" | "PostToolUse" => true,
        _ => false,
    }
}

/// 留板只记身份、显示信息和最后一次真实证据时间，不缓存灯色，不用扫描时间续期。
/// 宿主退出后保留至窗口结束的时间戳阻止旧文件被同形态的另一个宿主捡走。
#[derive(Default)]
pub(crate) struct SessionRoster {
    views: BTreeMap<LogicalSessionKey, u32>,
    seen: BTreeMap<LogicalSessionKey, Observation>,
    previous_ids: Vec<String>,
}

struct Observation {
    pid: u32,
    last_ts: i64,
    project_path: String,
    title: Option<String>,
    awaiting_parent: bool,
}

/// 主、子回合的序号分别归并。子任务可以阻断根卡，但没有结束根回合的资格。
#[derive(Default, Debug, Clone)]
pub(crate) struct ChildEvidence {
    pub hooks: Vec<HookEvent>,
    pub statusline: Option<StatusLineFrame>,
    pub summary: Option<SummaryRecord>,
}
impl ChildEvidence {
    pub fn last_ts(&self) -> i64 {
        self.hooks
            .iter()
            .map(|e| e.ts)
            .max()
            .max(self.statusline.as_ref().map(|f| f.ts))
            .max(self.summary.as_ref().and_then(|s| s.updated_at))
            .unwrap_or_default()
    }
}

fn is_abnormal_stop(ev: &HookEvent) -> bool {
    ev.event == "Stop" && super::status::abnormal_reason(ev.termination_reason.as_deref()).is_some()
}

#[derive(Default)]
struct Signals<'a> {
    summary: Option<&'a SummaryRecord>,
    statusline: Option<&'a StatusLineFrame>,
    hooks: Vec<&'a HookEvent>,
    // 按子会话独立收敛，子 Stop 不进入根回合的执行序列。
    children: HashMap<&'a str, (i64, bool)>,
    child_evidence: BTreeMap<&'a str, ChildEvidence>,
}

impl<'a> Signals<'a> {
    fn child(&mut self, id: &'a str, ts: i64, running: bool) {
        let entry = self.children.entry(id).or_insert((ts, running));
        if ts > entry.0 || (ts == entry.0 && !running) {
            *entry = (ts, running);
        }
    }
}

pub(crate) fn in_board_window(ts: i64, now_ts: i64) -> bool {
    (0..=crate::monitor::session_scan::SCAN_FRESH_SECS as i64).contains(&now_ts.saturating_sub(ts))
}

pub(crate) type ParentIndex<'a> = HashMap<(HostForm, &'a str), Option<&'a str>>;

/// parent_conversation_id 是单跳。父链只索引本端，不把另一端镜像当成归属依据。
pub(crate) fn parent_index(summaries: &[SummaryRecord]) -> ParentIndex<'_> {
    summaries
        .iter()
        .filter(|s| summary_origin(s).is_none_or(|origin| origin == s.form))
        .map(|s| {
            (
                (HostForm::from(s.form), s.conversation_id.as_str()),
                s.root_conversation_id
                    .as_deref()
                    .filter(|id| !id.is_empty()),
            )
        })
        .collect()
}

/// 旧版 Hook 不一定给出根 ID。在选宿主和聚合信号前都走这个解析函数，
/// 已知是子任务却无法核实完整父链时，不能退回把子任务独立上板。
pub(crate) fn signal_root<'a>(
    form: ProcessForm,
    cid: &'a str,
    explicit: Option<&'a str>,
    parents: &ParentIndex<'a>,
) -> Option<&'a str> {
    if let Some(root) = explicit.filter(|s| !s.is_empty()) {
        return Some(root);
    }
    let form = HostForm::from(form);
    if !parents.contains_key(&(form, cid)) {
        return Some(cid);
    }
    summary_root(form, cid, parents, &HashMap::new())
}

fn summary_root<'a>(
    form: HostForm,
    mut id: &'a str,
    parents: &ParentIndex<'a>,
    explicit_roots: &ParentIndex<'a>,
) -> Option<&'a str> {
    // 对异常循环或过深父链限定查找工作量。
    for _ in 0..64 {
        if let Some(explicit) = explicit_roots.get(&(form, id)) {
            return *explicit;
        }
        match parents.get(&(form, id))? {
            Some(parent) => id = parent,
            None => return Some(id),
        }
    }
    None
}

impl SessionRoster {
    pub(crate) fn remember_created_cli(
        &mut self,
        pid: u32,
        generation: u64,
        root: &str,
        last_ts: i64,
        dir: &str,
    ) -> bool {
        let key = LogicalSessionKey {
            form: HostForm::Cli,
            generation,
            root_conversation_id: root.to_owned(),
        };
        if pid == 0
            || generation == 0
            || last_ts < generation as i64
            || !crate::monitor::hook_listener::session_id_allowed(root)
            || self
                .seen
                .get(&key)
                .is_some_and(|old| old.pid != pid || old.awaiting_parent)
        {
            return false;
        }
        self.seen.entry(key).or_insert_with(|| Observation {
            pid,
            last_ts,
            title: None,
            project_path: dir.to_owned(),
            awaiting_parent: false,
        });
        true
    }

    /// 活钩子、已绑定根及一次冷恢复候选可点查旧摘要。旧行仅供核对父链和身份，
    /// 不会替代当前 24 小时内的实际活动证据。
    pub(crate) fn known_roots(
        &self,
        hosts: &[LiveHost],
        form: ProcessForm,
        now: i64,
    ) -> Vec<String> {
        let live = |pid, generation| {
            hosts
                .iter()
                .any(|h| h.pid == pid && h.generation == generation && h.form == form)
        };
        let seen = self
            .seen
            .iter()
            .filter(|(key, obs)| {
                key.form == form.into()
                    && in_board_window(obs.last_ts, now)
                    && live(obs.pid, key.generation)
            })
            .map(|(key, _)| key.root_conversation_id.clone());
        let cached = self.previous_ids.iter().filter_map(|sid| {
            let (f, g, p, id) = super::parse_session_id(sid)?;
            (f == form && live(p, g)).then(|| id.to_owned())
        });
        seen.chain(cached).collect()
    }

    pub(crate) fn with_previous_ids(previous_ids: Vec<String>) -> Self {
        Self {
            previous_ids,
            ..Default::default()
        }
    }

    /// 恢复只借用已上过板的身份。缓存状态与 last_seen 都不能充当原生活动证据；
    /// 同端、同一活 PID、启动秒、根 ID 及原生更新时间必须同时成立。
    pub(crate) fn prepare(
        &mut self,
        input: &DiscoveryInput,
        parents: &ParentIndex<'_>,
        now_ts: i64,
    ) {
        self.seen
            .retain(|_, obs| in_board_window(obs.last_ts, now_ts));
        if !self.previous_ids.is_empty() {
            let rows: HashMap<_, _> = input
                .summaries
                .iter()
                .filter(|s| summary_origin(s).is_none_or(|origin| origin == s.form))
                .map(|s| ((HostForm::from(s.form), s.conversation_id.as_str()), s))
                .collect();
            let mut candidates = BTreeMap::new();
            for sid in std::mem::take(&mut self.previous_ids) {
                let Some((form, generation, pid, id)) = super::parse_session_id(&sid) else {
                    continue;
                };
                if !input
                    .live_hosts
                    .iter()
                    .any(|h| h.form == form && h.pid == pid && h.generation == generation)
                {
                    continue;
                }
                let Some(row) = rows.get(&(form.into(), id)) else {
                    // 数据库暂时被占用或摘要尚未恢复时留待下一拍；只保留仍活着的原宿主。
                    self.previous_ids.push(sid);
                    continue;
                };
                let Some(last_ts) = row
                    .updated_at
                    .filter(|&ts| ts >= generation as i64 && in_board_window(ts, now_ts))
                else {
                    continue;
                };
                if row
                    .root_conversation_id
                    .as_deref()
                    .is_some_and(|root| !root.is_empty() && root != id)
                {
                    continue;
                }
                let key = LogicalSessionKey {
                    form: form.into(),
                    generation,
                    root_conversation_id: id.to_owned(),
                };
                candidates
                    .entry(key)
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some(Observation {
                        pid,
                        last_ts,
                        project_path: row.project_path.clone().unwrap_or_default(),
                        title: row.title.clone(),
                        awaiting_parent: false,
                    }));
            }
            for (key, observation) in candidates {
                if let Some(observation) = observation {
                    self.seen.entry(key).or_insert(observation);
                }
            }
        }
        // 旧版可能先发缺根的子 Hook，下一拍摘要才补齐父链。此时合并暂时独立的卡，
        // 不沿用子标题，不让子任务以独立根的身份继续开放读取。
        let moves: Vec<_> = self
            .seen
            .iter_mut()
            .filter_map(|(child, observation)| {
                let id = child.root_conversation_id.as_str();
                parents.get(&(child.form, id))?.as_ref()?;
                // 已确认非根，但中间父记录还未到达时先撤销独立展示和读取资格。
                // 即使下一拍整个摘要库暂不可读，也不能再以子 ID 单独出卡。
                observation.awaiting_parent = true;
                let root = summary_root(child.form, id, parents, &HashMap::new())?;
                (root != id).then(|| (child.clone(), root.to_owned()))
            })
            .collect();
        for (child, root) in moves {
            let Some(mut observation) = self.seen.remove(&child) else {
                continue;
            };
            observation.title = None;
            observation.project_path.clear();
            observation.awaiting_parent = false;
            let key = LogicalSessionKey {
                root_conversation_id: root,
                ..child
            };
            self.seen
                .entry(key)
                .and_modify(|prior| {
                    if prior.pid == observation.pid {
                        prior.last_ts = prior.last_ts.max(observation.last_ts);
                    }
                })
                .or_insert(observation);
        }
    }

    /// 每轮只接受本次在场核验的视图。同根保留原卡，首次展示按最早创建的
    /// 已核验窗口选代表。展示代表不授予写资格，读取仍须核实原始出生时刻。
    pub(crate) fn attach_views(
        &mut self,
        input: &mut DiscoveryInput,
        mut views: Vec<super::statusline::ViewFrame>,
        parents: &ParentIndex<'_>,
        now: i64,
    ) {
        self.views.clear();
        views.sort_by_key(|v| v.born);
        for v in views {
            let frame = v.frame;
            let id = &frame.conversation_id;
            if frame.ts > now
                || signal_root(ProcessForm::Cli, id, None, parents) != Some(id.as_str())
            {
                continue;
            }
            let Some(h) = input.live_hosts.iter().find(|h| {
                h.pid == v.pid
                    && h.form == ProcessForm::Cli
                    && Some(h.generation as i64) == frame.generation_ts
                    && h.generation as i64 <= frame.ts
            }) else {
                continue;
            };
            let key = LogicalSessionKey {
                form: HostForm::Cli,
                generation: h.generation,
                root_conversation_id: id.clone(),
            };
            let existing = self
                .views
                .iter()
                .find(|(k, _)| k.root_conversation_id == *id);
            if existing.is_some() && !self.seen.get(&key).is_some_and(|o| o.pid == v.pid) {
                continue;
            }
            self.views.retain(|k, _| k.root_conversation_id != *id);
            input.statuslines.retain(|(_, f)| f.conversation_id != *id);
            self.views.insert(key, v.pid);
            input.statuslines.push((h.generation, frame));
        }
    }

    /// 没有显式代际的信号优先沿用同根唯一的存活绑定。多个候选时不以焦点或新旧猜归属。
    pub(crate) fn anchor(
        &self,
        hosts: &[LiveHost],
        form: ProcessForm,
        root: &str,
        ts: i64,
        generation: Option<i64>,
    ) -> Option<u64> {
        if let Some((key, _)) = self
            .views
            .iter()
            .find(|(k, _)| k.form == HostForm::from(form) && k.root_conversation_id == root)
        {
            return (key.generation as i64 <= ts
                && generation.is_none_or(|g| g == key.generation as i64))
            .then_some(key.generation);
        }
        let eligible = |host: &&LiveHost| {
            host.form == form
                && host.generation > 0
                && host.generation as i64 <= ts
                && generation.is_none_or(|g| g == host.generation as i64)
        };
        let mut candidates = hosts.iter().filter(eligible);
        let first = candidates.next()?;
        if candidates.next().is_none() {
            return Some(first.generation);
        }
        let mut known = self.seen.iter().filter(|(key, old)| {
            key.form == HostForm::from(form)
                && key.root_conversation_id == root
                && in_board_window(old.last_ts, ts.max(old.last_ts))
                && hosts
                    .iter()
                    .filter(eligible)
                    .any(|h| h.pid == old.pid && h.generation == key.generation)
        });
        let (key, _) = known.next()?;
        known.next().is_none().then_some(key.generation)
    }

    #[cfg(test)]
    fn discover(&mut self, input: &DiscoveryInput, now_ts: i64) -> Vec<DiscoveredSession> {
        let parents = parent_index(&input.summaries);
        self.prepare(input, &parents, now_ts);
        self.discover_indexed(input, now_ts, &parents)
    }

    /// 仅同代的观察器、状态行和活跃摘要有首次建卡资格。空闲摘要只能刷新已见的卡。
    pub(crate) fn discover_indexed(
        &mut self,
        input: &DiscoveryInput,
        now_ts: i64,
        parents: &ParentIndex<'_>,
    ) -> Vec<DiscoveredSession> {
        if input.live_hosts.is_empty() {
            return Vec::new();
        }
        let views = std::mem::take(&mut self.views);
        let mut signals: BTreeMap<LogicalSessionKey, Signals<'_>> = BTreeMap::new();
        // 启动时间只有秒精度。同秒多宿主时只允许原先已经绑定的 PID，
        // 不按 PID 大小、枚举顺序或窗口焦点决定根会话归属。
        let live_host = |form: HostForm, generation, known_pid: Option<u32>| {
            let mut matching = input.live_hosts.iter().filter(|h| {
                HostForm::from(h.form) == form && h.generation == generation && generation != 0
            });
            if let Some(pid) = known_pid {
                if let Some(prior) = matching.clone().find(|h| h.pid == pid) {
                    return Some(prior);
                }
            }
            let first = matching.next()?;
            matching.next().is_none().then_some(first)
        };
        let mut retired = HashMap::new();
        for (key, previous) in &self.seen {
            if live_host(key.form, key.generation, Some(previous.pid))
                .is_some_and(|h| h.pid == previous.pid)
            {
                signals.entry(key.clone()).or_default();
            } else {
                let last = retired
                    .entry((key.form, key.root_conversation_id.as_str()))
                    .or_insert(0);
                *last = (*last).max(previous.last_ts);
            }
        }
        let retired_at = |form, id: &str| retired.get(&(form, id)).copied().unwrap_or(0);
        let mut hook_roots = HashMap::new();
        for (form, generation, ev) in &input.hooks {
            if ev.ts < *generation as i64 || !in_board_window(ev.ts, now_ts) {
                continue;
            }
            let cid = ev
                .conversation_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ev.session_id);
            let Some(id) = signal_root(*form, cid, ev.root_conversation_id.as_deref(), parents)
            else {
                continue;
            };
            if cid.is_empty() || ev.ts <= retired_at((*form).into(), id) {
                continue;
            }
            let key = LogicalSessionKey {
                form: (*form).into(),
                generation: *generation,
                root_conversation_id: id.to_string(),
            };
            if live_host(
                key.form,
                *generation,
                views
                    .get(&key)
                    .copied()
                    .or_else(|| self.seen.get(&key).map(|o| o.pid)),
            )
            .is_none()
            {
                continue;
            }
            let row = signals.entry(key).or_default();
            if ev
                .root_conversation_id
                .as_deref()
                .is_some_and(|s| !s.is_empty())
            {
                hook_roots
                    .entry((HostForm::from(*form), cid))
                    .and_modify(|value| {
                        if *value != Some(id) {
                            *value = None;
                        }
                    })
                    .or_insert(Some(id));
            }
            if cid == id {
                row.hooks.push(ev);
            } else {
                row.child(cid, ev.ts, hook_is_active_subagent_event(ev));
                row.child_evidence
                    .entry(cid)
                    .or_default()
                    .hooks
                    .push(ev.clone());
            }
        }
        for (generation, frame) in &input.statuslines {
            let Some(root) = signal_root(ProcessForm::Cli, &frame.conversation_id, None, parents)
            else {
                continue;
            };
            let key = LogicalSessionKey {
                form: HostForm::Cli,
                generation: *generation,
                root_conversation_id: root.to_owned(),
            };
            let prior = self.seen.get(&key);
            let Some(host) = live_host(
                key.form,
                *generation,
                views.get(&key).copied().or_else(|| prior.map(|o| o.pid)),
            ) else {
                continue;
            };
            if prior.is_some_and(|o| o.pid != host.pid && frame.ts <= o.last_ts)
                || frame.conversation_id.is_empty()
                || (frame.generation_ts.is_none() && frame.ts <= retired_at(HostForm::Cli, root))
                || frame.ts < *generation as i64
                || (if views.get(&key) == Some(&host.pid) {
                    frame.ts > now_ts
                } else {
                    !in_board_window(frame.ts, now_ts)
                })
                || frame
                    .generation_ts
                    .is_some_and(|ts| ts != *generation as i64)
            {
                continue;
            }
            let row = signals.entry(key).or_default();
            if frame.conversation_id != root {
                let source = row
                    .child_evidence
                    .entry(&frame.conversation_id)
                    .or_default();
                if source
                    .statusline
                    .as_ref()
                    .is_none_or(|sl| sl.ts <= frame.ts)
                {
                    source.statusline = Some(frame.clone());
                }
                // 子任务自身的空闲不能为主会话确认完成。
                match frame.status.as_deref() {
                    Some("idle") => row.child(
                        &frame.conversation_id,
                        frame.ts,
                        frame.has_running_subagent == Some(true),
                    ),
                    Some("working" | "running" | "tool_use" | "reviewing") => {
                        row.child(&frame.conversation_id, frame.ts, true)
                    }
                    _ => {}
                }
                continue;
            }
            if row.statusline.is_none_or(|prev| prev.ts <= frame.ts) {
                row.statusline = Some(frame);
            }
        }

        for rec in &input.summaries {
            let Some(ts) = rec.updated_at.filter(|ts| *ts <= now_ts) else {
                continue;
            };
            let origin = summary_origin(rec);
            if origin.is_some_and(|f| f != rec.form) || rec.conversation_id.is_empty() {
                continue;
            }
            let form = HostForm::from(rec.form);
            let Some(id) = summary_root(form, &rec.conversation_id, parents, &hook_roots) else {
                continue;
            };
            if ts <= retired_at(form, id) {
                continue;
            }
            // 摘要不含 PID。优先匹配同根唯一的已绑定实例，仍有歧义时不猜宿主。
            let mut hosts = input.live_hosts.iter().filter(|host| {
                host.form == rec.form && host.generation > 0 && host.generation as i64 <= ts
            });
            let Some(first) = hosts.next() else { continue };
            let key = |h: &LiveHost| LogicalSessionKey {
                form,
                generation: h.generation,
                root_conversation_id: id.to_owned(),
            };
            let identity = if hosts.next().is_none() {
                key(first)
            } else {
                let mut matching = input
                    .live_hosts
                    .iter()
                    .filter(|h| h.form == rec.form && h.generation as i64 <= ts)
                    .filter_map(|h| {
                        let k = key(h);
                        let host = live_host(
                            form,
                            k.generation,
                            views
                                .get(&k)
                                .copied()
                                .or_else(|| self.seen.get(&k).map(|o| o.pid)),
                        )?;
                        (h.pid == host.pid && signals.contains_key(&k)).then_some(k)
                    });
                let Some(one) = matching.next() else { continue };
                if matching.next().is_some() {
                    continue;
                }
                one
            };
            // 只接纳本次由活窗直达的原根。定向返回的旧行仍可否决同代的更早空闲帧。
            if !in_board_window(ts, now_ts)
                && (id != rec.conversation_id || !views.contains_key(&identity))
            {
                continue;
            }
            if origin.is_none() && !signals.contains_key(&identity) {
                continue;
            }
            let row = signals.entry(identity).or_default();
            if id != rec.conversation_id {
                let source = row.child_evidence.entry(&rec.conversation_id).or_default();
                if source
                    .summary
                    .as_ref()
                    .is_none_or(|s| s.updated_at <= rec.updated_at)
                {
                    source.summary = Some(rec.clone());
                }
                if summary_state_is_running(rec) || summary_state_is_explicitly_idle_or_killed(rec)
                {
                    row.child(&rec.conversation_id, ts, summary_state_is_running(rec));
                }
            } else if row
                .summary
                .is_none_or(|prev| prev.updated_at <= rec.updated_at)
            {
                row.summary = Some(rec);
            }
        }

        let mut cards = Vec::new();
        for (identity, row) in signals {
            if identity.form == HostForm::Cli
                && views.keys().any(|k| {
                    k.root_conversation_id == identity.root_conversation_id && k != &identity
                })
            {
                // 根已由另一代在场窗口接管，移除旧展示代表，避免空帧后重复出卡。
                self.seen.remove(&identity);
                continue;
            }
            let Some(host) = live_host(
                identity.form,
                identity.generation,
                views
                    .get(&identity)
                    .copied()
                    .or_else(|| self.seen.get(&identity).map(|o| o.pid)),
            ) else {
                continue;
            };
            let prior = self.seen.get(&identity).filter(|old| old.pid == host.pid);
            if prior.is_some_and(|old| old.awaiting_parent)
                && !row.hooks.iter().any(|ev| {
                    ev.root_conversation_id.as_deref()
                        == Some(identity.root_conversation_id.as_str())
                })
            {
                continue;
            }
            // 冷启动时无代际的旧 Stop / idle 快照可能来自另一已退出的 CLI。
            // 仅已见同代卡、显式绑定帧，或同代活动信号可以入板。
            let hook_ts = row.hooks.iter().map(|ev| ev.ts).max();
            let active_hook = row
                .hooks
                .iter()
                .filter(|ev| hook_is_active_subagent_event(ev) || is_abnormal_stop(ev))
                .map(|ev| ev.ts)
                .max();
            let frame_ts = row
                .statusline
                .filter(|sl| {
                    sl.generation_ts == Some(identity.generation as i64)
                        || sl.tool_confirmation_pending == Some(true)
                        || sl.task_count.is_some_and(|n| n > 0)
                        || sl.status.as_deref() == Some("error")
                        || sl.has_running_subagent == Some(true)
                        || sl.status.as_deref().is_some_and(|state| {
                            matches!(
                                state.to_ascii_lowercase().as_str(),
                                "working" | "running" | "tool_use" | "reviewing"
                            )
                        })
                })
                .map(|sl| sl.ts);
            let child_block_ts = row
                .child_evidence
                .values()
                .filter_map(|child| {
                    child
                        .hooks
                        .iter()
                        .filter(|e| is_abnormal_stop(e))
                        .map(|e| e.ts)
                        .max()
                        .max(
                            child
                                .statusline
                                .as_ref()
                                .filter(|f| {
                                    f.tool_confirmation_pending == Some(true)
                                        || matches!(
                                            f.status.as_deref(),
                                            Some("error" | "reviewing")
                                        )
                                })
                                .map(|f| f.ts),
                        )
                        .max(
                            child
                                .summary
                                .as_ref()
                                .filter(|s| {
                                    super::current::classify(
                                        s.run_state.as_deref().unwrap_or_default(),
                                        "",
                                        None,
                                    )
                                    .reason()
                                    .is_some()
                                })
                                .and_then(|s| s.updated_at),
                        )
                })
                .max();
            let active_ts = row
                .summary
                .filter(|s| {
                    summary_state_is_running(s)
                        || (s.killed != Some(true)
                            && super::current::classify(
                                s.run_state.as_deref().unwrap_or_default(),
                                "",
                                None,
                            )
                            .reason()
                            .is_some())
                })
                .and_then(|s| s.updated_at)
                .max(active_hook)
                .max(child_block_ts)
                .max(frame_ts)
                .max(
                    row.children
                        .values()
                        .filter(|(_, running)| *running)
                        .map(|(ts, _)| *ts)
                        .max(),
                );
            if prior.is_none() && active_ts.is_none() {
                continue;
            }
            let start = identity.generation as i64;
            if row
                .hooks
                .iter()
                .any(|ev| ev.event == "SessionEnd" && Some(ev.ts) >= active_ts)
            {
                self.seen.remove(&identity);
                continue;
            }
            let summary = row
                .summary
                .filter(|rec| rec.updated_at.is_some_and(|ts| ts >= start));
            let statusline = row
                .statusline
                .filter(|sl| sl.ts >= start && sl.generation_ts.is_none_or(|g| g == start));
            let last_ts = hook_ts
                .max(statusline.map(|sl| sl.ts))
                .max(summary.and_then(|s| s.updated_at))
                .max(prior.map(|old| old.last_ts))
                .max(child_block_ts)
                .max(row.children.values().map(|(ts, _)| *ts).max())
                .expect("建卡时必须已有同代证据");
            let active_subagent_count = row
                .children
                .values()
                .filter(|(ts, busy)| *busy && *ts >= start)
                .count();
            let project_path = summary
                .and_then(|s| s.project_path.clone())
                .or_else(|| {
                    prior
                        .filter(|old| !old.project_path.is_empty())
                        .map(|old| old.project_path.clone())
                })
                .or_else(|| host.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()))
                .unwrap_or_default();
            let title = summary
                .and_then(|s| s.title.clone())
                .or_else(|| prior.and_then(|old| old.title.clone()));
            self.seen.insert(
                identity.clone(),
                Observation {
                    pid: host.pid,
                    last_ts,
                    project_path: project_path.clone(),
                    title: title.clone(),
                    awaiting_parent: false,
                },
            );
            let mut child_evidence: Vec<_> = row
                .child_evidence
                .into_iter()
                .map(|(id, source)| (id.to_owned(), source))
                .collect();
            child_evidence.sort_by_key(|(_, source)| std::cmp::Reverse(source.last_ts()));
            cards.push(DiscoveredSession {
                digest: Default::default(),
                child_evidence,
                key: identity,
                pid: host.pid,
                form: host.form,
                project_path,
                title,
                summary: summary.cloned(),
                active_subagent_count,
                has_running_subagent: active_subagent_count > 0,
                hooks: row
                    .hooks
                    .into_iter()
                    .filter(|ev| ev.ts >= start)
                    .cloned()
                    .collect(),
                statusline: statusline.cloned(),
                last_evidence_ts: last_ts,
            });
        }
        cards
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn make_real_summary_db(
        path: &Path,
        app_data_dir: &str,
        rows: &[(&str, Option<&str>, &str, &str, &str, &str, &str)],
    ) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                parent_conversation_id TEXT,
                title TEXT,
                step_count INTEGER,
                last_modified_time datetime,
                workspace_uris TEXT,
                status TEXT,
                project_id TEXT,
                not_fully_idle numeric DEFAULT false,
                killed numeric DEFAULT false,
                app_data_dir TEXT
            );",
        )
        .unwrap();
        for (id, parent_id, proj, status, not_fully_idle, killed, modified) in rows {
            let uri = if cfg!(windows) {
                format!("file:///C:{proj}")
            } else {
                format!("file://{proj}")
            };
            let uris = serde_json::json!([uri]).to_string();
            conn.execute(
                "INSERT INTO conversation_summaries (
                    conversation_id, parent_conversation_id, title, step_count,
                    last_modified_time, workspace_uris, status, project_id,
                    not_fully_idle, killed, app_data_dir
                ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, 'proj-1', ?7, ?8, ?9)",
                rusqlite::params![
                    id,
                    parent_id,
                    format!("title-{id}"),
                    modified,
                    uris,
                    status,
                    not_fully_idle,
                    killed,
                    app_data_dir
                ],
            )
            .unwrap();
        }
    }

    fn hook_ev(event: &str, conv_id: &str, root_id: Option<&str>, ts: i64) -> HookEvent {
        HookEvent {
            event: event.into(),
            ts,
            last_event_at: format!("{ts}"),
            session_id: conv_id.into(),
            conversation_id: Some(conv_id.into()),
            root_conversation_id: root_id.map(ToOwned::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn agy_p2_session_recovery() {
        let discover_sessions =
            |input: &DiscoveryInput| SessionRoster::default().discover(input, 1_700_002_100);
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let [(app_form, app_root), (cli_form, cli_root)] = data_roots(home);
        std::fs::create_dir_all(&app_root).unwrap();
        std::fs::create_dir_all(&cli_root).unwrap();

        // 1) 真实 conversation_summaries.db schema：跨库 16 条历史会话，只读打开不创建/不批量上板
        let app_db = app_root.join(SUMMARY_DB_FILENAME);
        let cli_db = cli_root.join(SUMMARY_DB_FILENAME);
        let hist_rows: Vec<(
            String,
            Option<String>,
            String,
            String,
            String,
            String,
            String,
        )> = (0..16)
            .map(|i| {
                (
                    format!("hist-{i}"),
                    None,
                    "/work/shared".to_string(),
                    "CASCADE_RUN_STATUS_IDLE".to_string(),
                    "0".to_string(),
                    "false".to_string(),
                    format!("2026-12-19 03:30:{i:02}.656223+00:00"),
                )
            })
            .collect();
        let refs: Vec<(&str, Option<&str>, &str, &str, &str, &str, &str)> = hist_rows
            .iter()
            .map(|(a, b, c, d, e, f, g)| {
                (
                    a.as_str(),
                    b.as_deref(),
                    c.as_str(),
                    d.as_str(),
                    e.as_str(),
                    f.as_str(),
                    g.as_str(),
                )
            })
            .collect();
        make_real_summary_db(&app_db, &app_root.to_string_lossy(), &refs);
        make_real_summary_db(&cli_db, &cli_root.to_string_lossy(), &refs);

        let app_summaries = read_summary_db_readonly(app_form, &app_db);
        let cli_summaries = read_summary_db_readonly(cli_form, &cli_db);
        assert_eq!(app_summaries.len(), 16, "应只读读出 App 摘要库 16 条记录");
        assert_eq!(cli_summaries.len(), 16, "应只读读出 CLI 摘要库 16 条记录");
        assert_eq!(
            app_summaries[0].project_path.as_deref(),
            Some(if cfg!(windows) {
                r"C:\work\shared"
            } else {
                "/work/shared"
            })
        );

        // 缺库 / 损坏不崩溃不创建
        let missing = tmp.path().join("nope.db");
        assert!(read_summary_db_readonly(app_form, &missing).is_empty());
        assert!(!missing.exists(), "缺库时绝不得创建空数据库");

        // L1：无活宿主时零上板
        let empty = discover_sessions(&DiscoveryInput {
            live_hosts: vec![],
            summaries: [app_summaries.clone(), cli_summaries.clone()].concat(),
            ..Default::default()
        });
        assert!(empty.is_empty(), "无活宿主不得批量上板 16 个历史会话");

        // 2) 双端同目录并行：按 (form, generation, root_conversation_id) 分卡，绝不合并
        let live_app = LiveHost {
            pid: 1001,
            generation: 1_700_001_000,
            form: ProcessForm::App,
            cwd: Some(PathBuf::from("/work/shared")),
        };
        let live_cli = LiveHost {
            pid: 2001,
            generation: 1_700_002_000,
            form: ProcessForm::Cli,
            cwd: Some(PathBuf::from("/work/shared")),
        };
        let mut summaries = app_summaries;
        summaries.extend(cli_summaries);
        // 故意混入一条 app_data_dir 指向 CLI 却标记为 App 的错误记录，验证交叉核对过滤
        summaries.push(SummaryRecord {
            form: ProcessForm::App,
            conversation_id: "hist-0".into(),
            root_conversation_id: None,
            title: Some("wrong-cross-root".into()),
            project_path: Some("/work/wrong".into()),
            run_state: Some("CASCADE_RUN_STATUS_RUNNING".into()),
            not_fully_idle: Some(true),
            killed: Some(false),
            app_data_dir: Some("/Users/dev/.gemini/antigravity-cli".into()),
            artifact_count: None,
            last_user_input_ts: None,
            updated_at: Some(1_999_999_999),
        });
        let hooks = vec![
            (
                ProcessForm::App,
                live_app.generation,
                hook_ev("PreInvocation", "hist-0", Some("hist-0"), 1_700_001_010),
            ),
            (
                ProcessForm::Cli,
                live_cli.generation,
                hook_ev("PreInvocation", "hist-0", Some("hist-0"), 1_700_002_010),
            ),
        ];
        let cards = discover_sessions(&DiscoveryInput {
            live_hosts: vec![live_app.clone(), live_cli.clone()],
            summaries: summaries.clone(),
            hooks: hooks.clone(),
            statuslines: vec![],
        });
        assert_eq!(
            cards.len(),
            2,
            "双端同目录并行且同会话 ID 时必须按 form 分成两张卡，且不带出其余 15 个历史条目"
        );
        let app_card = cards.iter().find(|c| c.form == ProcessForm::App).unwrap();
        assert_ne!(
            app_card.title.as_deref(),
            Some("wrong-cross-root"),
            "app_data_dir 指向 CLI 的摘要记录绝不得误归到 App 卡"
        );

        // 3) 子任务通过 parent_conversation_id 归并到主卡；缺根 ID 不猜父级；空闲/已杀子任务收敛
        let parent_child_summaries = vec![
            SummaryRecord {
                form: ProcessForm::Cli,
                conversation_id: "root-a".into(),
                root_conversation_id: None,
                title: Some("main".into()),
                project_path: Some("/work/shared".into()),
                run_state: Some("CASCADE_RUN_STATUS_IDLE".into()),
                not_fully_idle: Some(true),
                killed: Some(false),
                app_data_dir: Some("/Users/dev/.gemini/antigravity-cli".into()),
                artifact_count: None,
                last_user_input_ts: None,
                updated_at: Some(1_700_002_050),
            },
            SummaryRecord {
                form: ProcessForm::Cli,
                conversation_id: "child-1".into(),
                root_conversation_id: Some("root-a".into()),
                title: Some("sub".into()),
                project_path: Some("/work/shared".into()),
                run_state: Some("CASCADE_RUN_STATUS_RUNNING".into()),
                not_fully_idle: Some(true),
                killed: Some(false),
                app_data_dir: Some("/Users/dev/.gemini/antigravity-cli".into()),
                artifact_count: None,
                last_user_input_ts: None,
                updated_at: Some(1_700_002_051),
            },
            SummaryRecord {
                form: ProcessForm::Cli,
                conversation_id: "orphan-legacy".into(),
                root_conversation_id: None,
                title: Some("legacy".into()),
                project_path: Some("/work/shared".into()),
                run_state: Some("CASCADE_RUN_STATUS_RUNNING".into()),
                not_fully_idle: Some(true),
                killed: Some(false),
                app_data_dir: Some("/Users/dev/.gemini/antigravity-cli".into()),
                artifact_count: None,
                last_user_input_ts: None,
                updated_at: Some(1_700_002_052),
            },
        ];
        let pc_hooks = vec![
            (
                ProcessForm::Cli,
                live_cli.generation,
                hook_ev("PreInvocation", "root-a", Some("root-a"), 1_700_002_050),
            ),
            (
                ProcessForm::Cli,
                live_cli.generation,
                hook_ev("PreInvocation", "child-1", Some("root-a"), 1_700_002_051),
            ),
            (
                ProcessForm::Cli,
                live_cli.generation,
                hook_ev("PreInvocation", "orphan-legacy", None, 1_700_002_052),
            ),
        ];
        let pc_cards = discover_sessions(&DiscoveryInput {
            live_hosts: vec![live_cli.clone()],
            summaries: parent_child_summaries.clone(),
            hooks: pc_hooks.clone(),
            statuslines: vec![],
        });
        assert_eq!(
            pc_cards.len(),
            2,
            "child-1 应归并到 root-a，orphan-legacy 应独立成卡"
        );
        let root_card = pc_cards
            .iter()
            .find(|c| c.key.root_conversation_id == "root-a")
            .unwrap();
        assert_eq!(root_card.active_subagent_count, 1);
        assert!(root_card.has_running_subagent);

        // 子任务 summary 更新为 IDLE 且晚于最新子 Hook → 必须从 running_child_ids 收敛移除
        let mut converged_summaries = parent_child_summaries;
        converged_summaries[1].run_state = Some("CASCADE_RUN_STATUS_IDLE".into());
        converged_summaries[1].not_fully_idle = Some(false);
        converged_summaries[1].updated_at = Some(1_700_002_099);
        let converged_cards = discover_sessions(&DiscoveryInput {
            live_hosts: vec![live_cli.clone()],
            summaries: converged_summaries,
            hooks: pc_hooks,
            statuslines: vec![],
        });
        let root_converged = converged_cards
            .iter()
            .find(|c| c.key.root_conversation_id == "root-a")
            .unwrap();
        assert_eq!(
            root_converged.active_subagent_count, 0,
            "子任务 summary 明确空闲且无更新活跃 Hook 时应收敛移除"
        );
        assert!(!root_converged.has_running_subagent);

        // 4) 强杀宿主后缺失 Stop、摘要库残留 idle：立即撤下活动卡，不产生完成通知
        let killed_cards = discover_sessions(&DiscoveryInput {
            live_hosts: vec![live_cli], // App 已被强杀
            summaries,
            hooks,
            statuslines: vec![],
        });
        assert!(
            killed_cards.iter().all(|c| c.form != ProcessForm::App),
            "强杀 App 后即使摘要库残留 idle，也必须立即撤下 App 活动卡"
        );

        // 5) L3 24h stat 预过滤 + L2 SessionFileScan 缓存复用
        let tdir = tmp.path().join("transcripts");
        std::fs::create_dir_all(&tdir).unwrap();
        let fresh_file = tdir.join("fresh.jsonl");
        let stale_file = tdir.join("stale.jsonl");
        std::fs::write(&fresh_file, "{\"conversationId\":\"fresh-1\"}\n").unwrap();
        std::fs::write(&stale_file, "{\"conversationId\":\"stale-1\"}\n").unwrap();

        let now = SystemTime::now();
        let stale_time =
            now - Duration::from_secs(crate::monitor::session_scan::SCAN_FRESH_SECS + 120);
        let f = std::fs::File::options()
            .write(true)
            .open(&stale_file)
            .unwrap();
        f.set_modified(stale_time).unwrap();
        drop(f);

        let scan = SessionFileScan::new("test-agy-p2-transcript");
        let calls = AtomicUsize::new(0);
        let parse_fn = |p: &Path| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some(TranscriptDigest {
                last_user: None,
                message: Some((
                    "user".into(),
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                )),
                step: None,
                cwd: Some("/work/shared".into()),
                title: None,
            })
        };

        assert!(metadata_with(&scan, &fresh_file, now, parse_fn).is_some());
        assert!(metadata_with(&scan, &stale_file, now, parse_fn).is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "超窗文件不得被打开解析，仅新鲜文件解析 1 次"
        );
        assert!(metadata_with(&scan, &fresh_file, now, parse_fn).is_some());
        assert!(metadata_with(&scan, &stale_file, now, parse_fn).is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "相同 (mtime, size) 应命中 L2 缓存不重复解析"
        );
    }

    /// C1 回归：真实 datetime 文本、Go 零值与 numeric 布尔列零跳过解析。
    #[test]
    fn agy_p2_real_summary_schema_and_go_zero_value() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join(SUMMARY_DB_FILENAME);
        let app_dir = "/Users/dev/.gemini/antigravity";
        make_real_summary_db(
            &db,
            app_dir,
            &[
                (
                    "real-ts",
                    None,
                    "/work/a",
                    "CASCADE_RUN_STATUS_RUNNING",
                    "true",
                    "0",
                    "2026-12-19 03:30:22.656223+00:00",
                ),
                (
                    "go-zero",
                    None,
                    "/work/b",
                    "CASCADE_RUN_STATUS_IDLE",
                    "false",
                    "1",
                    "0001-01-01 00:00:00+00:00",
                ),
                (
                    "unix-sec",
                    None,
                    "/work/c",
                    "CASCADE_RUN_STATUS_IDLE",
                    "1",
                    "false",
                    "1700000123",
                ),
            ],
        );
        let recs = read_summary_db_readonly(ProcessForm::App, &db);
        assert_eq!(recs.len(), 3, "真实 schema 下不得跳过任何行");

        let real_ts = recs
            .iter()
            .find(|r| r.conversation_id == "real-ts")
            .unwrap();
        assert_eq!(real_ts.not_fully_idle, Some(true));
        assert_eq!(real_ts.killed, Some(false));
        let expected_ts = chrono::DateTime::parse_from_rfc3339("2026-12-19T03:30:22.656223+00:00")
            .unwrap()
            .timestamp();
        assert_eq!(real_ts.updated_at, Some(expected_ts));

        let go_zero = recs
            .iter()
            .find(|r| r.conversation_id == "go-zero")
            .unwrap();
        assert_eq!(go_zero.updated_at, None, "Go 零值时间必须解析为 None");
        assert_eq!(go_zero.not_fully_idle, Some(false));
        assert_eq!(go_zero.killed, Some(true));

        let unix_sec = recs
            .iter()
            .find(|r| r.conversation_id == "unix-sec")
            .unwrap();
        assert_eq!(unix_sec.updated_at, Some(1_700_000_123));
        assert_eq!(unix_sec.not_fully_idle, Some(true));
        assert_eq!(unix_sec.killed, Some(false));
    }

    /// M2 回归：无 Hook 事件时，活跃摘要库记录与活跃 statusLine 帧仍可独立建卡。
    #[test]
    fn agy_p2_discover_from_active_summary_and_statusline() {
        let discover_sessions =
            |input: &DiscoveryInput| SessionRoster::default().discover(input, 1_700_002_100);
        let app_host = LiveHost {
            pid: 1001,
            generation: 1_700_000_100,
            form: ProcessForm::App,
            cwd: Some(PathBuf::from("/work/app")),
        };
        let cli_host = LiveHost {
            pid: 2001,
            generation: 1_700_000_200,
            form: ProcessForm::Cli,
            cwd: Some(PathBuf::from("/work/cli")),
        };
        let cards = discover_sessions(&DiscoveryInput {
            live_hosts: vec![app_host, cli_host],
            summaries: vec![
                SummaryRecord {
                    form: ProcessForm::App,
                    conversation_id: "sum-running".into(),
                    root_conversation_id: None,
                    title: Some("Active Summary".into()),
                    project_path: Some("/work/app".into()),
                    run_state: Some("CASCADE_RUN_STATUS_RUNNING".into()),
                    not_fully_idle: Some(false),
                    killed: Some(false),
                    app_data_dir: Some("/Users/dev/.gemini/antigravity".into()),
                    artifact_count: None,
                    last_user_input_ts: None,
                    updated_at: Some(1_700_000_110),
                },
                SummaryRecord {
                    form: ProcessForm::App,
                    conversation_id: "sum-killed".into(),
                    root_conversation_id: None,
                    title: Some("Killed".into()),
                    project_path: Some("/work/app".into()),
                    run_state: Some("CASCADE_RUN_STATUS_RUNNING".into()),
                    not_fully_idle: Some(true),
                    killed: Some(true),
                    app_data_dir: Some("/Users/dev/.gemini/antigravity".into()),
                    artifact_count: None,
                    last_user_input_ts: None,
                    updated_at: Some(1_700_000_111),
                },
            ],
            hooks: vec![],
            statuslines: vec![(
                1_700_000_200,
                StatusLineFrame {
                    conversation_id: "sl-active".into(),
                    status: Some("reviewing".into()),
                    cycle_mode: Some("plan".into()),
                    artifact_count: None,
                    tool_confirmation_pending: Some(true),
                    task_count: None,
                    has_running_subagent: None,
                    ts: 1_700_000_210,
                    generation_ts: Some(1_700_000_200),
                },
            )],
        });
        assert_eq!(
            cards.len(),
            2,
            "应由活跃摘要与活跃 statusLine 建出 2 张卡，排除 killed"
        );
        assert!(cards
            .iter()
            .any(|c| c.key.root_conversation_id == "sum-running" && c.form == ProcessForm::App));
        assert!(cards
            .iter()
            .any(|c| c.key.root_conversation_id == "sl-active" && c.form == ProcessForm::Cli));
    }

    #[test]
    fn agy_p2_same_second_hosts_keep_bound_pid_and_do_not_guess_an_unknown_root() {
        let mut roster = SessionRoster::default();
        let mut input = DiscoveryInput {
            live_hosts: vec![LiveHost {
                pid: 42,
                generation: 100,
                form: ProcessForm::App,
                cwd: None,
            }],
            hooks: vec![(
                ProcessForm::App,
                100,
                hook_ev("PreInvocation", "root", None, 100),
            )],
            ..Default::default()
        };
        assert_eq!(roster.discover(&input, 100)[0].pid, 42);
        input.live_hosts.push(LiveHost {
            pid: 17,
            ..input.live_hosts[0].clone()
        });
        input.hooks.clear();
        assert_eq!(roster.discover(&input, 101)[0].pid, 42);
        assert_eq!(
            roster.anchor(&input.live_hosts, ProcessForm::App, "root", 101, None),
            Some(100)
        );
        assert_eq!(
            roster.anchor(&input.live_hosts, ProcessForm::App, "unknown", 101, None),
            None
        );
        input.hooks = vec![
            (
                ProcessForm::App,
                100,
                hook_ev("PostInvocation", "root", None, 101),
            ),
            (
                ProcessForm::App,
                100,
                hook_ev("PreInvocation", "unknown", None, 101),
            ),
        ];
        let cards = roster.discover(&input, 102);
        assert_eq!(cards.len(), 1);
        assert_eq!((cards[0].pid, cards[0].last_evidence_ts), (42, 101));
        input.hooks.pop();
        input.live_hosts.remove(0);
        assert!(roster.discover(&input, 103).is_empty());
    }

    #[test]
    fn agy_p2_restart_restores_only_the_same_live_host_and_fresh_native_evidence() {
        let host = LiveHost {
            pid: 13,
            generation: 100,
            form: ProcessForm::App,
            cwd: None,
        };
        let row = |id: &str, ts| SummaryRecord {
            form: ProcessForm::App,
            conversation_id: id.into(),
            root_conversation_id: None,
            title: Some(id.into()),
            project_path: None,
            run_state: Some("IDLE".into()),
            not_fully_idle: Some(false),
            killed: None,
            app_data_dir: Some("antigravity".into()),
            artifact_count: None,
            last_user_input_ts: None,
            updated_at: Some(ts),
        };
        let mut input = DiscoveryInput {
            live_hosts: vec![
                host.clone(),
                LiveHost {
                    pid: 9,
                    ..host.clone()
                },
            ],
            summaries: vec![
                row("seen", 200),
                row("history", 201),
                row("before", 99),
                row("other", 201),
                row("wrong", 200),
                row("expired", 101),
                row("ambiguous", 200),
            ],
            ..Default::default()
        };
        let cached = [
            "agy:app:100:13:seen",
            "agy:app:100:13:before",
            "agy:app:100:14:other",
            "agy:app:99:13:wrong",
            "agy:app:100:13:expired",
            "agy:cli:100:13:history",
            "agy:app:100:13:ambiguous",
            "agy:app:100:9:ambiguous",
            "agy:app:100:history",
        ]
        .map(str::to_owned)
        .to_vec();
        let mut roster = SessionRoster::with_previous_ids(cached);
        let rows = std::mem::take(&mut input.summaries);
        assert!(roster.discover(&input, 86_549).is_empty());
        input.summaries = rows;
        let cards = roster.discover(&input, 86_550);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].pid, 13);
        assert_eq!(cards[0].key.root_conversation_id, "seen");
        assert_eq!(cards[0].last_evidence_ts, 200);
        input.summaries.clear();
        assert_eq!(roster.discover(&input, 86600).len(), 1);
        assert!(roster.discover(&input, 86601).is_empty());
    }

    #[test]
    fn agy_p2_mirrored_unknown_roots_and_parent_cycles_cannot_create_cards() {
        let row = |id: &str, parent: Option<&str>, active: bool| SummaryRecord {
            form: ProcessForm::App,
            conversation_id: id.into(),
            root_conversation_id: parent.map(str::to_owned),
            title: None,
            project_path: None,
            run_state: Some(if active { "RUNNING" } else { "IDLE" }.into()),
            not_fully_idle: Some(active),
            killed: None,
            app_data_dir: Some("antigravity".into()),
            artifact_count: None,
            last_user_input_ts: None,
            updated_at: Some(110),
        };
        let mut unreliable = row("mirrored", None, true);
        unreliable.app_data_dir = None;
        let mut cli = unreliable.clone();
        cli.form = ProcessForm::Cli;
        cli.app_data_dir = Some("/work/antigravity-test".into());
        let mut input = DiscoveryInput {
            live_hosts: vec![
                LiveHost {
                    pid: 10,
                    generation: 100,
                    form: ProcessForm::App,
                    cwd: None,
                },
                LiveHost {
                    pid: 11,
                    generation: 100,
                    form: ProcessForm::Cli,
                    cwd: None,
                },
            ],
            summaries: vec![
                unreliable,
                cli,
                row("A", None, false),
                row("B", Some("A"), false),
                row("C", Some("B"), true),
                row("D", Some("E"), true),
                row("E", Some("D"), true),
                row("broken", Some("missing"), true),
            ],
            ..Default::default()
        };
        let mut roster = SessionRoster::default();
        let cards = roster.discover(&input, 115);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].key.root_conversation_id, "A");
        assert_eq!(cards[0].active_subagent_count, 1);
        for id in ["C", "broken", "D"] {
            input.hooks.push((
                ProcessForm::App,
                100,
                hook_ev("PreInvocation", id, None, 111),
            ));
        }
        let cards = roster.discover(&input, 115);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].key.root_conversation_id, "A");
        assert_eq!(cards[0].last_evidence_ts, 111);
        assert_eq!(cards[0].active_subagent_count, 1);
        assert!(cards[0].hooks.is_empty(), "子任务不能进入主回合");
        input.hooks.push((
            ProcessForm::App,
            100,
            hook_ev("PreInvocation", "mirrored", None, 111),
        ));
        let cards = roster.discover(&input, 116);
        assert_eq!(cards.len(), 2);
        assert!(cards.iter().all(|c| c.pid == 10));

        // 第一次扫描还没有摘要，后补的父链应同时修正已留板身份。
        let mut late = SessionRoster::default();
        let rows = std::mem::take(&mut input.summaries);
        input.hooks.truncate(1);
        let early = late.discover(&input, 116);
        assert_eq!(early[0].key.root_conversation_id, "C");
        input.summaries = vec![row("C", Some("B"), true)];
        assert!(late.discover(&input, 116).is_empty());
        input.summaries.clear();
        assert!(late.discover(&input, 116).is_empty());
        input.summaries = rows;
        let corrected = late.discover(&input, 117);
        assert_eq!(corrected.len(), 1);
        assert_eq!(corrected[0].key.root_conversation_id, "A");
        assert_eq!(corrected[0].active_subagent_count, 1);
        assert_eq!(corrected[0].last_evidence_ts, 111);
    }

    #[test]
    fn agy_p2_file_uris_use_local_path_decoding_only() {
        let path = |s: &str| extract_project_path_from_workspace_uris(Some(s.to_string()));
        #[cfg(unix)]
        assert_eq!(
            path("file:///tmp/a%20b/%E4%B8%AD").as_deref(),
            Some("/tmp/a b/中")
        );
        #[cfg(windows)]
        assert_eq!(path("file:///C:/Work%20A").as_deref(), Some(r"C:\Work A"));
        assert_eq!(path("/a%20b").as_deref(), Some("/a%20b"));
        assert!(path("file://other/path").is_none());
        assert!(path("https://example.invalid/literal").is_none());
    }

    #[test]
    fn agy_p2_live_generations_same_root_do_not_share_evidence() {
        let mut roster = SessionRoster::default();
        let mut input = DiscoveryInput {
            live_hosts: vec![LiveHost {
                pid: 1,
                generation: 100,
                form: ProcessForm::Cli,
                cwd: None,
            }],
            hooks: vec![(
                ProcessForm::Cli,
                100,
                hook_ev("PreInvocation", "shared", None, 110),
            )],
            ..Default::default()
        };
        assert_eq!(roster.discover(&input, 120).len(), 1);
        input.live_hosts.push(LiveHost {
            pid: 2,
            generation: 200,
            form: ProcessForm::Cli,
            cwd: None,
        });
        input.hooks = vec![(
            ProcessForm::Cli,
            200,
            hook_ev("PreInvocation", "shared", None, 220),
        )];
        let cards = roster.discover(&input, 230);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].last_evidence_ts, 110);
        assert!(cards[0].hooks.is_empty());
        assert_eq!(cards[1].last_evidence_ts, 220);
        assert_eq!(cards[1].pid, 2);
        input.live_hosts.pop();
        input.hooks[0].1 = 100;
        let remaining = roster.discover(&input, 240);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].last_evidence_ts, 110);
        assert!(remaining[0].hooks.is_empty());
        input.hooks = vec![(
            ProcessForm::Cli,
            100,
            hook_ev("SessionEnd", "shared", None, 250),
        )];
        assert!(roster.discover(&input, 251).is_empty());
    }

    #[test]
    fn agy_p2_cold_idle_requires_explicit_generation_or_observed_activity() {
        let mut roster = SessionRoster::default();
        let mut input = DiscoveryInput {
            live_hosts: vec![LiveHost {
                pid: 3,
                generation: 100,
                form: ProcessForm::Cli,
                cwd: None,
            }],
            ..Default::default()
        };
        for i in 0..16 {
            let id = format!("stale-{i}");
            input
                .hooks
                .push((ProcessForm::Cli, 100, hook_ev("Stop", &id, None, 300)));
            input.statuslines.push((
                100,
                StatusLineFrame {
                    conversation_id: id,
                    status: Some("idle".into()),
                    ts: 301,
                    generation_ts: None,
                    artifact_count: Some(4),
                    has_running_subagent: None,
                    cycle_mode: None,
                    tool_confirmation_pending: None,
                    task_count: None,
                },
            ));
        }
        assert!(roster.discover(&input, 400).is_empty());
        input.statuslines[3].1.generation_ts = Some(100);
        let restored = roster.discover(&input, 401);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].key.root_conversation_id, "stale-3");
        input.statuslines.clear();
        assert_eq!(roster.discover(&input, 301 + 86400).len(), 1);
        assert!(roster.discover(&input, 302 + 86400).is_empty());
    }
}

#[test]
fn agy_p4_t04_same_second_distinct_roots_and_shared_card() {
    use super::statusline::ViewFrame;
    let mut roster = SessionRoster::default();
    let mut input = DiscoveryInput {
        live_hosts: [12, 13]
            .into_iter()
            .map(|pid| LiveHost {
                pid,
                generation: 20,
                form: ProcessForm::Cli,
                cwd: None,
            })
            .collect(),
        ..Default::default()
    };
    let views = |pid, id: &str| ViewFrame {
        pid,
        born: 20_000_000 + pid as u64,
        order: 25_000_000,
        frame: serde_json::from_value(
            serde_json::json!({"conversationId":id,"ts":25,"generationTs":20,"status":"idle"}),
        )
        .unwrap(),
    };
    let parents = HashMap::new();
    roster.attach_views(
        &mut input,
        vec![views(13, "shared"), views(12, "shared")],
        &parents,
        25,
    );
    let cards = roster.discover_indexed(&input, 25, &parents);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].pid, 12);
    input.statuslines.clear();
    roster.attach_views(
        &mut input,
        vec![views(13, "other"), views(12, "shared")],
        &parents,
        25,
    );
    let cards = roster.discover_indexed(&input, 25, &parents);
    assert_eq!(cards.len(), 2);
    assert!(cards
        .iter()
        .any(|c| c.key.root_conversation_id == "other" && c.pid == 13));
}

#[cfg(test)]
mod view_regression {
    use super::super::statusline::ViewFrame;
    use super::*;
    fn host(pid: u32, generation: u64) -> LiveHost {
        LiveHost {
            pid,
            generation,
            form: ProcessForm::Cli,
            cwd: None,
        }
    }
    fn frame(pid: u32, generation: u64, id: &str) -> ViewFrame {
        ViewFrame{pid,born:generation*1_000_000+pid as u64,order:25_000_000,
        frame:serde_json::from_value(serde_json::json!({"conversationId":id,"ts":25,"generationTs":generation,"status":"idle"})).unwrap()}
    }
    #[test]
    fn agy_p4_t04_switch_does_not_revive_previous_representative() {
        let mut roster = SessionRoster::default();
        let mut input = DiscoveryInput {
            live_hosts: vec![host(12, 20), host(13, 21)],
            ..Default::default()
        };
        let parents = HashMap::new();
        for views in [
            vec![frame(12, 20, "X")],
            vec![frame(12, 20, "Y"), frame(13, 21, "X")],
            vec![frame(12, 20, "Y")],
        ] {
            input.statuslines.clear();
            roster.attach_views(&mut input, views, &parents, 25);
            let cards = roster.discover_indexed(&input, 25, &parents);
            assert_eq!(
                cards
                    .iter()
                    .filter(|c| c.key.root_conversation_id == "X")
                    .count(),
                1
            );
        }
    }
    #[test]
    fn agy_p4_t04_first_scan_keeps_abnormal_stop() {
        let mut roster = SessionRoster::default();
        let mut input = DiscoveryInput {
            live_hosts: vec![host(12, 20), host(13, 20)],
            ..Default::default()
        };
        let parents = HashMap::new();
        roster.attach_views(
            &mut input,
            vec![frame(13, 20, "X"), frame(12, 20, "Y")],
            &parents,
            26,
        );
        let gen = roster
            .anchor(&input.live_hosts, ProcessForm::Cli, "X", 26, None)
            .unwrap();
        input.hooks.push((
            ProcessForm::Cli,
            gen,
            HookEvent {
                event: "Stop".into(),
                session_id: "X".into(),
                ts: 26,
                termination_reason: Some("ERROR".into()),
                ..Default::default()
            },
        ));
        let cards = roster.discover_indexed(&input, 26, &parents);
        let card = cards.iter().find(|c| c.pid == 13).unwrap();
        assert!(card
            .hooks
            .iter()
            .any(|e| e.termination_reason.as_deref() == Some("ERROR")));
    }
}
