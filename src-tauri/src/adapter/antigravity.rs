// Antigravity adapter — App 与 CLI（agy）共用工具族。
//
// P1 提供工具族注册、独立安装识别（App / CLI 分别可见）与资源作用域边界；
// P2 启用双端独立进程发现（ProcessForm::App / ProcessForm::Cli）、宿主代际锚点
// （pid + start_time）与只观察不干预的 Hook 通道（默认不注册 PreToolUse，H3）。
// App 与 CLI 的数据根与资源作用域在 services::resource::antigravity 中独立解析，
// 不通过通用 primary_skill_dir / mcp_config_path 暴露，避免被既有补链、清理、
// 插件安装或配置改写入侵。

pub(crate) mod launch;
#[cfg(test)]
mod tests_r4_wp2;

use super::*;
use crate::monitor::antigravity::discovery::{in_board_window, SessionRoster};

/// 进程快照条目（纯数据，便于跨平台合成快照单元测试）。
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessSnapshotItem {
    pub pid: u32,
    pub start_time: u64,
    pub cpu_usage: f32,
    pub name: String,
    pub exe: Option<std::path::PathBuf>,
    pub cmd: Vec<String>,
    pub cwd: Option<std::path::PathBuf>,
}

/// 已分类的 Antigravity 宿主进程，附带实例代际锚点（`pid` + `start_time`）。
#[derive(Debug, Clone, PartialEq)]
pub struct ClassifiedAntigravityProcess {
    pub pid: u32,
    pub start_time: u64,
    pub cpu_usage: f32,
    pub cwd: Option<std::path::PathBuf>,
    pub exe: Option<std::path::PathBuf>,
    pub form: ProcessForm,
}

impl From<ClassifiedAntigravityProcess> for AgentProcess {
    fn from(p: ClassifiedAntigravityProcess) -> Self {
        Self {
            pid: p.pid,
            cpu_usage: p.cpu_usage,
            cwd: p.cwd,
            exe: p.exe,
            form: p.form,
        }
    }
}

/// 默认注册的 Antigravity Hook 事件（只观察不干预，**默认绝不包含 `PreToolUse`**，H3）。
pub const ANTIGRAVITY_DEFAULT_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "PreInvocation",
    "PostInvocation",
    "Stop",
    "PostToolUse",
];

/// 短命 CLI 管理子命令：不应作为会话宿主进程上板。
const SHORT_LIVED_CLI_SUBCOMMANDS: &[&str] = &[
    "usage",
    "acp",
    "remote-control",
    "conversations",
    "plugin",
    "plugins",
    "mcp",
    "help",
    "version",
    "login",
    "logout",
    "auth",
    "update",
    "upgrade",
    "doctor",
    "config",
    "completion",
    "status",
];

fn basename_lower(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    // 兼容在 macOS 单测中传入 Windows 反斜杠路径
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(&raw);
    base.to_ascii_lowercase()
}

fn is_helper_or_aux_process(item: &ProcessSnapshotItem) -> bool {
    let name_lower = item.name.to_ascii_lowercase();
    let exe_lower = item
        .exe
        .as_ref()
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    const AUX_KEYWORDS: &[&str] = &[
        "helper",
        "crashpad",
        "updater",
        "squirrel",
        "frameworks/",
        "frameworks\\",
    ];
    AUX_KEYWORDS
        .iter()
        .any(|kw| name_lower.contains(kw) || exe_lower.contains(kw))
}

fn is_app_main_process(item: &ProcessSnapshotItem) -> bool {
    if is_helper_or_aux_process(item)
        || item
            .cmd
            .iter()
            .any(|arg| arg.to_ascii_lowercase().starts_with("--type="))
    {
        return false;
    }
    let name_lower = item.name.to_ascii_lowercase();
    let exe_base = item.exe.as_ref().map(|p| basename_lower(p));
    let exe_lower = item
        .exe
        .as_ref()
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    let matches_mac_bundle = exe_lower.contains("antigravity.app/contents/macos/antigravity");
    let matches_exe_name = matches!(
        exe_base.as_deref(),
        Some("antigravity" | "antigravity.exe" | "antigravity-desktop")
    );
    let matches_proc_name = matches!(
        name_lower.as_str(),
        "antigravity" | "antigravity.exe" | "antigravity-desktop"
    );

    matches_mac_bundle || matches_exe_name || matches_proc_name
}

/// 已知带值 CLI flag：扫描首个位置参数时跳过紧跟其后的参数值，避免 `agy --model usage` 误杀。
const CLI_VALUE_FLAGS: &[&str] = &[
    "--model",
    "-m",
    "--cwd",
    "--config",
    "--profile",
    "--resume",
    "-r",
    "--session",
    "--format",
    "--output",
    "-o",
    "--add-dir",
    "--settings",
    "--agent",
    "--conversation",
    "--project",
    "--prompt-interactive",
    "-i",
    "--mode",
    "--log-file",
    "--system",
    "--permission-mode",
    "--effort",
];

fn is_short_lived_cli_command(cmd: &[String]) -> bool {
    cmd.get(1..)
        .is_none_or(|args| launch::classify(args) == launch::Launch::Other)
}

fn is_cli_tui_process(item: &ProcessSnapshotItem) -> bool {
    if is_helper_or_aux_process(item) {
        return false;
    }
    let name_lower = item.name.to_ascii_lowercase();
    let exe_base = item.exe.as_ref().map(|p| basename_lower(p));
    let is_agy_name = matches!(
        name_lower.as_str(),
        "agy" | "agy.exe" | "agy.cmd" | "agy.bat"
    ) || matches!(
        exe_base.as_deref(),
        Some("agy" | "agy.exe" | "agy.cmd" | "agy.bat")
    );
    if !is_agy_name {
        return false;
    }
    !is_short_lived_cli_command(&item.cmd)
        && launch::classify(item.cmd.get(1..).unwrap_or(&[])) != launch::Launch::DeliveryShape
        && !launch::is_delivery(item.pid, item.start_time)
}

/// 业务原窗候选判定：同时核对内存投递登记与 argv 投递形态（跨重启仍排除 D）。
pub(crate) fn is_business_cli_process(item: &ProcessSnapshotItem) -> bool {
    is_cli_tui_process(item)
}

/// 从进程快照识别并分类 Antigravity App 主进程与手开 `agy` CLI 进程。
///
/// 双端同目录并行时分别保留各自 `(pid, start_time, form)` 记录，绝不合并。
pub fn classify_process_snapshot(
    items: &[ProcessSnapshotItem],
) -> Vec<ClassifiedAntigravityProcess> {
    let mut out = Vec::new();
    for item in items {
        let form = if is_app_main_process(item) {
            ProcessForm::App
        } else if is_business_cli_process(item) {
            ProcessForm::Cli
        } else {
            continue;
        };
        out.push(ClassifiedAntigravityProcess {
            pid: item.pid,
            start_time: item.start_time,
            cpu_usage: item.cpu_usage,
            cwd: item.cwd.clone(),
            exe: item.exe.clone(),
            form,
        });
    }
    out
}

/// 从 `sysinfo::System` 发现活着的 Antigravity App 与 `agy` CLI 宿主进程。
pub fn find_antigravity_processes(system: &System) -> Vec<ClassifiedAntigravityProcess> {
    let items: Vec<ProcessSnapshotItem> = system
        .processes()
        .iter()
        .map(|(pid, proc_info)| ProcessSnapshotItem {
            pid: pid.as_u32(),
            start_time: proc_info.start_time(),
            cpu_usage: proc_info.cpu_usage(),
            name: proc_info.name().to_string_lossy().to_string(),
            exe: proc_info.exe().map(|p| p.to_path_buf()),
            cmd: proc_info
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_string())
                .collect(),
            cwd: proc_info.cwd().map(|p| p.to_path_buf()),
        })
        .collect();
    classify_process_snapshot(&items)
}

/// 只枚举在场候选，不读历史目录。无帧的独立窗口不能证明与目标同根。
pub(crate) fn current_cli_hosts() -> Vec<(u32, u64)> {
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if let Some(hosts) = crate::r6_harness::current_hosts() {
        return hosts;
    }
    #[cfg(test)]
    return Vec::new();
    #[cfg(not(test))]
    {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        let pids: Vec<_> = sys
            .processes()
            .iter()
            .filter_map(|(pid, p)| {
                matches!(
                    p.name().to_string_lossy().to_ascii_lowercase().as_str(),
                    "agy" | "agy.exe"
                )
                .then_some(*pid)
            })
            .collect();
        if pids.is_empty() {
            return vec![];
        }
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing()
                .with_cmd(UpdateKind::Always)
                .with_exe(UpdateKind::Always),
        );
        find_antigravity_processes(&sys)
            .into_iter()
            .filter(|p| p.form == ProcessForm::Cli)
            .map(|p| (p.pid, p.start_time))
            .collect()
    }
}

/// 仅刷新指定 Antigravity 宿主 PID 的启动时间戳（`start_time` 作为实例代际锚点）。
fn lookup_process_start_times(pids: &[u32]) -> std::collections::HashMap<u32, u64> {
    let mut map = std::collections::HashMap::with_capacity(pids.len());
    if pids.is_empty() {
        return map;
    }
    let sys_pids: Vec<sysinfo::Pid> = pids
        .iter()
        .map(|&pid| sysinfo::Pid::from_u32(pid))
        .collect();
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&sys_pids), true);
    for &pid in pids {
        if let Some(proc_info) = system.process(sysinfo::Pid::from_u32(pid)) {
            map.insert(pid, proc_info.start_time());
        }
    }
    map
}

/// 运行和结束共用 24 小时新鲜窗，是否成卡还要核对宿主代际。
fn read_antigravity_hook_events_from(
    events_dir: &std::path::Path,
    now_ts: i64,
) -> Vec<crate::monitor::hooks::HookEvent> {
    let Some(events) = crate::monitor::antigravity::legacy_events::EventDirectory::open(events_dir)
    else {
        return Vec::new();
    };
    let Ok(entries) = events.entries() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with("ag-view-")
            || name.starts_with(crate::monitor::antigravity::statusline::STATUSLINE_FILE_PREFIX)
            || name.starts_with("ag-observer")
        {
            continue;
        }
        let Some(sid) = name.strip_suffix(".json") else {
            continue;
        };
        let sid = sid
            .strip_prefix("ag-cli-")
            .or_else(|| sid.strip_prefix("ag-app-"))
            .unwrap_or(sid);
        if !crate::monitor::hook_listener::session_id_allowed(sid) {
            continue;
        }
        let Ok(raw) = events.read(&path) else {
            continue;
        };
        let Ok(ev) = serde_json::from_slice::<crate::monitor::hooks::HookEvent>(&raw) else {
            continue;
        };
        let is_agy = ev.conversation_id.is_some()
            || ev.root_conversation_id.is_some()
            || ev
                .transcript_path
                .as_deref()
                .is_some_and(|p| p.to_ascii_lowercase().contains("antigravity"));
        if !is_agy {
            continue;
        }
        if !in_board_window(ev.ts, now_ts) {
            continue;
        }
        out.push(ev);
    }
    if events.current() {
        out
    } else {
        Vec::new()
    }
}

fn infer_form_from_hook(ev: &crate::monitor::hooks::HookEvent) -> Option<ProcessForm> {
    match crate::monitor::hook_listener::antigravity_form(ev.transcript_path.as_deref()?) {
        Some("cli") => Some(ProcessForm::Cli),
        Some("app") => Some(ProcessForm::App),
        _ => None,
    }
}

// 首次有宿主时只取一次既有状态缓存中的身份。灯色与证据时间每轮从原工具重算。
static ROSTER: once_cell::sync::Lazy<std::sync::Mutex<SessionRoster>> =
    once_cell::sync::Lazy::new(|| {
        use crate::database::session::{SessionDao, SessionDaoImpl};
        let ids = SessionDaoImpl
            .find_all_statuses()
            .into_iter()
            .filter_map(|(sid, agent, _)| (agent == "Antigravity").then_some(sid))
            .collect();
        std::sync::Mutex::new(SessionRoster::with_previous_ids(ids))
    });

/// 仅接收 D21 已核验的首句回读，使同目录多个 CLI 仍可按进程精确归属。
pub(crate) fn remember_created_cli(
    pid: u32,
    generation: u64,
    root: &str,
    ts: i64,
    dir: &str,
) -> bool {
    ROSTER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remember_created_cli(pid, generation, root, ts, dir)
}

/// 可注入测试根目录的 Antigravity 会话发现核心（与生产 `find_sessions` 共享同一路径）。
pub(crate) fn find_sessions_with_roots(
    processes: &[AgentProcess],
    home: &std::path::Path,
    events_dir: &std::path::Path,
    start_times: &std::collections::HashMap<u32, u64>,
    now_ts: i64,
    roster: &std::sync::Mutex<SessionRoster>,
) -> Vec<Session> {
    use crate::monitor::antigravity::discovery::{
        data_roots, metadata_with, parent_index, signal_root, DiscoveryInput, LiveHost,
        SUMMARY_DB_FILENAME, TRANSCRIPT_SCAN,
    };
    use crate::monitor::antigravity::status::{
        evaluate_with_step, latest_execution_num_for_generation, StatusEvalInput,
        DEFAULT_CLI_STOP_GRACE_SECS, DEFAULT_SILENT_RECHECK_SECS,
    };
    use crate::monitor::antigravity::statusline::read_all_statusline_frames;

    if processes.is_empty() {
        return Vec::new();
    }

    let live_hosts: Vec<LiveHost> = processes
        .iter()
        .filter_map(|p| {
            let generation = start_times.get(&p.pid).copied().filter(|g| *g > 0)?;
            // 临时投递客户端（D）即使跨重启丢了内存登记、或被测试直接放进进程列表，
            // 也不能作为业务宿主参与锚定或出卡。
            if p.form == ProcessForm::Cli
                && (launch::is_delivery(p.pid, generation)
                    || launch::delivery_kind_for_generation(p.pid, generation)
                        == launch::DeliveryKind::Delivery)
            {
                return None;
            }
            Some(LiveHost {
                pid: p.pid,
                generation,
                form: p.form,
                cwd: p.cwd.clone(),
            })
        })
        .collect();
    if live_hosts.is_empty() {
        return Vec::new();
    }

    let cpu_by_pid: std::collections::HashMap<u32, f32> =
        processes.iter().map(|p| (p.pid, p.cpu_usage)).collect();

    let roots = data_roots(home);
    let event_tree = crate::monitor::hook_listener::cli_root::event_tree(events_dir);
    let mut raw_hooks = read_antigravity_hook_events_from(events_dir, now_ts);
    let mut views: Vec<_> = live_hosts
        .iter()
        .filter(|h| h.form == ProcessForm::Cli)
        .filter_map(|h| {
            crate::monitor::antigravity::statusline::live_view(events_dir, h.pid, h.generation)
        })
        // 受信活窗按已知精确出生直达，长时间静默不会把当前根变为历史采样。
        .filter(|v| v.frame.ts <= now_ts)
        .collect();
    let mut raw_statuslines = read_all_statusline_frames(events_dir);
    if event_tree.is_none()
        || event_tree != crate::monitor::hook_listener::cli_root::event_tree(events_dir)
    {
        raw_hooks.clear();
        views.clear();
        raw_statuslines.clear();
    }
    let mut summaries = Vec::new();
    for (form, root) in &roots {
        if !live_hosts.iter().any(|h| h.form == *form) {
            continue;
        }
        let mut ids = roster
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .known_roots(&live_hosts, *form, now_ts);
        for ev in raw_hooks
            .iter()
            .filter(|e| infer_form_from_hook(e) == Some(*form))
        {
            ids.push(
                ev.conversation_id
                    .as_ref()
                    .unwrap_or(&ev.session_id)
                    .clone(),
            );
            if let Some(key) = &ev.root_conversation_id {
                ids.push(key.clone());
            }
        }
        if *form == ProcessForm::Cli {
            ids.extend(views.iter().map(|v| v.frame.conversation_id.clone()));
            ids.extend(
                raw_statuslines
                    .iter()
                    .filter(|f| in_board_window(f.ts, now_ts))
                    .map(|f| f.conversation_id.clone()),
            );
        }
        summaries.extend(
            crate::monitor::antigravity::summary::read_board_summaries_with_ids(
                *form,
                &root.join(SUMMARY_DB_FILENAME),
                now_ts,
                &ids,
            ),
        );
    }
    let (mut discovered, verified_ids) = {
        // 文件 I/O 均在锁外完成。状态行明确给出代际时，先用它绑定同根的无代际 Hook。
        let mut input = DiscoveryInput {
            live_hosts,
            summaries,
            ..Default::default()
        };
        let parents = parent_index(&input.summaries);
        let mut roster = roster.lock().unwrap_or_else(|e| e.into_inner());
        roster.prepare(&input, &parents, now_ts);
        let mut observations = DiscoveryInput {
            live_hosts: input.live_hosts.clone(),
            ..Default::default()
        };
        roster.attach_views(&mut observations, views, &parents, now_ts);
        input.statuslines = observations.statuslines;
        let mut explicit: std::collections::HashMap<_, _> = input
            .statuslines
            .iter()
            .map(|(g, f)| (f.conversation_id.clone(), *g as i64))
            .collect();
        // 子任务也能给根提供代际提示，但不能据此屏蔽根本身的旧版状态行。
        let verified_ids: std::collections::HashSet<_> = explicit.keys().cloned().collect();
        for frame in raw_statuslines {
            if verified_ids.contains(&frame.conversation_id) || !in_board_window(frame.ts, now_ts) {
                continue;
            }
            let Some(root) = signal_root(ProcessForm::Cli, &frame.conversation_id, None, &parents)
            else {
                continue;
            };
            if let Some(generation) = roster.anchor(
                &input.live_hosts,
                ProcessForm::Cli,
                root,
                frame.ts,
                frame.generation_ts,
            ) {
                if frame.generation_ts.is_some() {
                    explicit.insert(root.to_owned(), generation as i64);
                }
                input.statuslines.push((generation, frame));
            }
        }
        for ev in raw_hooks {
            let Some(form) = infer_form_from_hook(&ev) else {
                continue;
            };
            let cid = ev
                .conversation_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ev.session_id);
            let Some(root) = signal_root(form, cid, ev.root_conversation_id.as_deref(), &parents)
            else {
                continue;
            };
            let hint = if form == ProcessForm::Cli {
                explicit.get(root).copied()
            } else {
                None
            };
            if let Some(generation) = roster.anchor(&input.live_hosts, form, root, ev.ts, hint) {
                input.hooks.push((form, generation, ev));
            }
        }
        (
            roster.discover_indexed(&input, now_ts, &parents),
            verified_ids,
        )
    };

    // 扫描时钟是整秒，文件修改时间含纳秒。同一秒刚写完的正文不能被当成未来记录。
    let now = std::time::UNIX_EPOCH + std::time::Duration::new(now_ts.max(0) as u64, 999_999_999);
    for ((form, root), scan) in roots.iter().zip(&TRANSCRIPT_SCAN) {
        let mut indexed = std::collections::HashSet::new();
        for card in discovered.iter_mut().filter(|c| c.form == *form) {
            use crate::monitor::antigravity::current;
            let id = &card.key.root_conversation_id;
            let start = card.key.generation as i64;
            if let Ok(Some(path)) = crate::monitor::antigravity::transcript::file(root, id) {
                indexed.insert(path.clone());
                if let Some(meta) = metadata_with(scan, &path, now, |path| {
                    current::digest(home, path, id, *form)
                }) {
                    if card.project_path.is_empty() {
                        card.project_path = meta.cwd.clone().unwrap_or_default();
                    }
                    if card.title.is_none() {
                        card.title = meta.title.clone();
                    }
                    card.digest = meta;
                }
            }
            let verified = *form == ProcessForm::Cli && verified_ids.contains(id);
            if let Some(step) = current::latest_step_for_root(root, id, start, now_ts, verified) {
                // 同一索引以当前数据库为准。较新的正式文件步骤可淘汰滞后的旧等待记录。
                let stale = card
                    .digest
                    .last_user
                    .is_some_and(|(idx, ts)| idx > step.idx && ts >= step.ts && ts <= now_ts)
                    || card
                        .summary
                        .as_ref()
                        .and_then(|summary| summary.last_user_input_ts)
                        .is_some_and(|ts| ts > step.ts && ts <= now_ts)
                    || (!step.state.pending()
                        && card.digest.step.as_ref().is_some_and(|s| {
                            s.idx > step.idx && s.ts >= step.ts && s.ts <= now_ts
                        }));
                if !stale {
                    card.digest.step = Some(step);
                }
            }
        }
        scan.retain_existing(&indexed);
    }

    discovered
        .into_iter()
        .map(|mut card| {
            let start = card.key.generation as i64;
            // 第二轮可能直接从 PreInvocation 开始。独立记录正式用户输入，即使其后
            // 已经落下助手回答或覆盖旧 Hook，也不能把前轮中断带到这一轮。
            let turn_start = card
                .digest
                .last_user
                .map(|(_, ts)| ts)
                .into_iter()
                .chain(card.summary.as_ref().and_then(|s| s.last_user_input_ts))
                .chain(
                    card.hooks
                        .iter()
                        .filter(|e| e.event == "SessionStart")
                        .map(|e| e.ts),
                )
                .filter(|ts| (start..=now_ts).contains(ts))
                .max()
                .unwrap_or(start);
            card.hooks.retain(|e| e.ts >= turn_start);
            if card.statusline.as_ref().is_some_and(|f| f.ts < turn_start) {
                card.statusline = None;
            }
            if card.digest.step.as_ref().is_some_and(|s| s.ts < turn_start) {
                card.digest.step = None;
            }
            let latest_exec =
                latest_execution_num_for_generation(&card.hooks, card.key.generation as i64);
            let mut eval = evaluate_with_step(
                &StatusEvalInput {
                    form: card.form,
                    host_alive: true,
                    host_generation_ts: card.key.generation as i64,
                    current_execution_num: latest_exec,
                    hooks: &card.hooks,
                    statusline: card.statusline.as_ref(),
                    summary: card.summary.as_ref(),
                    active_subagent_count: card.active_subagent_count,
                    has_running_subagent: card.has_running_subagent,
                    now_ts,
                    stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
                    silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
                },
                card.digest.step.as_ref(),
            );

            // 一张根卡始终优先展示其自身待办。子任务仅能向上报告阻断，
            // 不把子任务的 idle、Stop 或回合号当成主回合事实。
            if eval.status != SessionStatus::Waiting {
                let root = roots
                    .iter()
                    .find(|(form, _)| *form == card.form)
                    .map(|(_, root)| root);
                for (i, (id, child)) in card.child_evidence.iter().enumerate() {
                    if turn_start > child.last_ts() {
                        continue;
                    }
                    // 限定每张卡的附加 DB 打开数，Hook/状态行/摘要的判定不受此限制。
                    let step = root.filter(|_| i < 16).and_then(|path| {
                        crate::monitor::antigravity::current::latest_step(path, id, start, now_ts)
                    });
                    let child_status = evaluate_with_step(
                        &StatusEvalInput {
                            form: card.form,
                            host_alive: true,
                            host_generation_ts: start,
                            current_execution_num: latest_execution_num_for_generation(
                                &child.hooks,
                                start,
                            ),
                            hooks: &child.hooks,
                            statusline: child.statusline.as_ref(),
                            summary: child.summary.as_ref(),
                            active_subagent_count: 0,
                            has_running_subagent: false,
                            now_ts,
                            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
                            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
                        },
                        step.as_ref(),
                    );
                    if child_status.status == SessionStatus::Waiting
                        && child_status.evidence_ts.is_some_and(|ts| ts >= turn_start)
                    {
                        eval = child_status;
                        eval.status_reason = format!("subagent_{}", eval.status_reason);
                        break;
                    }
                }
            }

            let project_path = card.project_path;
            let title = card.title;
            let project_name = std::path::Path::new(&project_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("antigravity")
                .to_string();
            let last_activity_at = chrono::DateTime::from_timestamp(card.last_evidence_ts, 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default();
            let form_tag = match card.form {
                ProcessForm::App => "app",
                ProcessForm::Cli => "cli",
            };
            let cpu_usage = cpu_by_pid.get(&card.pid).copied().unwrap_or(0.0);

            Session {
                id: format!(
                    "agy:{form_tag}:{}:{}:{}",
                    card.key.generation, card.pid, card.key.root_conversation_id
                ),
                agent_type: AgentType::Antigravity,
                project_name,
                project_path,
                title,
                git_branch: None,
                github_url: None,
                turn_termination: eval.turn_termination(),
                status: eval.status,
                last_message: card.digest.message.as_ref().map(|(_, body)| body.clone()),
                last_message_role: card.digest.message.map(|(role, _)| role),
                last_message_subagent_report: false,
                flap_from_subagent_activity: false,
                last_activity_at,
                pid: card.pid,
                cpu_usage,
                active_subagent_count: card.active_subagent_count,
                form: card.form,
                jump_supported: crate::session::jump_supported_for(card.form),
                unread: false,
                unread_turned_green_at_ms: None,
                dsh_instance_id: None,
                dsh_subagent: None,
                pending_object_id: eval.pending_object_id,
                status_uncertain: Some(eval.status_uncertain),
                status_reason: Some(eval.status_reason),
            }
        })
        .collect()
}

pub struct AntigravityAdapter;

impl AgentAdapter for AntigravityAdapter {
    fn name(&self) -> &'static str {
        "Antigravity"
    }

    fn agent_type(&self) -> AgentType {
        AgentType::Antigravity
    }

    fn process_names(&self) -> &'static [&'static str] {
        &["antigravity", "agy"]
    }

    /// P2：双端独立进程发现（App 主进程 / 手开 `agy` TUI），过滤 Helper/Updater/短命命令。
    fn find_processes(&self, system: &System) -> Vec<AgentProcess> {
        find_antigravity_processes(system)
            .into_iter()
            .map(AgentProcess::from)
            .collect()
    }

    /// L1 零进程零解析：无活宿主直接早退。
    ///
    /// 真实生产调用链：按传入 PID 刷新 `start_time` 作为宿主代际 → 读取 `~/.tuvis/events` 中的
    /// Antigravity Hook 与 `ag-statusline-*.json` 快照 → 双根只读 `conversation_summaries.db`
    /// → 会话身份恢复与归并 → L2/L3 轻量 transcript 元信息补充 → `evaluate_status`。
    fn find_sessions(&self, processes: &[AgentProcess]) -> Vec<Session> {
        if processes.is_empty() {
            return Vec::new();
        }
        let Some(home) = dirs::home_dir() else {
            return Vec::new();
        };
        let events_dir = crate::monitor::hook_listener::default_events_dir();
        let pids: Vec<u32> = processes.iter().map(|p| p.pid).collect();
        let start_times = lookup_process_start_times(&pids);
        let now_ts = chrono::Utc::now().timestamp();
        find_sessions_with_roots(processes, &home, &events_dir, &start_times, now_ts, &ROSTER)
    }

    fn base_dir(&self) -> std::path::PathBuf {
        dirs::home_dir()
            .unwrap_or_default()
            .join(".gemini")
            .join("antigravity")
    }

    /// P2 启用只观察不干预的 Hook 通道（默认不含 `PreToolUse`，H3）。
    fn hook_supported(&self) -> bool {
        true
    }

    fn hook_event_case(&self) -> HookEventCase {
        HookEventCase::PascalCase
    }

    fn hook_events(&self) -> Vec<&'static str> {
        ANTIGRAVITY_DEFAULT_HOOK_EVENTS.to_vec()
    }

    fn hook_config_path(&self) -> Option<std::path::PathBuf> {
        dirs::home_dir().map(|h| h.join(".gemini").join("config").join("hooks.json"))
    }
}

/// 独立安装识别：App 与 CLI 不互证。
///
/// 识别口径（P0-B 双端证据：App 2.41.1 + agy 1.5.31）：
/// - App：应用包安装到系统应用目录（macOS `/Applications/Antigravity.app` 等）
///   且存在其可执行文件；不把 `~/.gemini/antigravity` 数据目录存在当成安装证据
///   （数据目录可能由登录/旧版本遗留）。
/// - CLI：`agy` 可执行文件可从有效 PATH 或常见用户安装位解析，且可执行。
///   只调用只读 stat/PATH 解析，不执行用户命令、不读取凭据。
pub fn detect_installations() -> AntigravityInstallation {
    AntigravityInstallation {
        app: app_installed(),
        cli: cli_installed(),
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityInstallation {
    pub app: bool,
    pub cli: bool,
}

fn app_installed() -> bool {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        candidates.push(std::path::PathBuf::from(
            "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
        ));
        if let Some(home) = dirs::home_dir() {
            candidates.push(
                home.join("Applications")
                    .join("Antigravity.app")
                    .join("Contents")
                    .join("MacOS")
                    .join("Antigravity"),
            );
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local = std::path::PathBuf::from(local);
            candidates.push(
                local
                    .join("Programs")
                    .join("Antigravity")
                    .join("Antigravity.exe"),
            );
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            candidates.push(
                std::path::PathBuf::from(pf)
                    .join("Antigravity")
                    .join("Antigravity.exe"),
            );
        }
        if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
            candidates.push(
                std::path::PathBuf::from(pf86)
                    .join("Antigravity")
                    .join("Antigravity.exe"),
            );
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        candidates.push(std::path::PathBuf::from("/usr/bin/antigravity-desktop"));
        candidates.push(std::path::PathBuf::from(
            "/usr/share/applications/antigravity.desktop",
        ));
    }
    candidates.iter().any(|p| p.is_file())
}

fn cli_installed() -> bool {
    let path_env = crate::linker::detector::effective_path();
    cli_installed_in(dirs::home_dir().as_deref(), &path_env)
}

/// 可注入 PATH/home 的 CLI 识别纯核：不执行命令、不触碰凭据。
pub(crate) fn cli_installed_in(home: Option<&std::path::Path>, path_env: &str) -> bool {
    for dir in std::env::split_paths(path_env).filter(|d| d.is_absolute()) {
        for name in agy_executable_names() {
            if crate::linker::program_locator::is_executable_file(&dir.join(name)) {
                return true;
            }
        }
    }
    if let Some(home) = home {
        for rel in [
            ".local/bin",
            ".cargo/bin",
            ".bun/bin",
            ".gemini/antigravity-cli/bin",
        ] {
            for name in agy_executable_names() {
                if crate::linker::program_locator::is_executable_file(&home.join(rel).join(name)) {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(windows)]
fn agy_executable_names() -> &'static [&'static str] {
    &["agy.exe", "agy.cmd", "agy.bat"]
}

#[cfg(not(windows))]
fn agy_executable_names() -> &'static [&'static str] {
    &["agy"]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R01–R03 / T1 注册验收：工具族唯一注册；App/CLI 安装识别分别计算；
    /// 通用资源入口不暴露 primary_skill_dir / MCP 配置路径（防默认误写）。
    #[test]
    fn agy_registration() {
        let a = crate::adapter::adapter_by_id("antigravity").unwrap();
        assert_eq!(a.agent_type().tool_id(), "antigravity");
        assert_eq!(
            crate::adapter::TOOL_IDS
                .iter()
                .filter(|id| **id == "antigravity")
                .count(),
            1
        );
        assert!(crate::adapter::primary_skill_dir("antigravity").is_none());
        // P2 已启用 hook_supported()（只观察不干预，默认不含 PreToolUse）
        assert!(a.hook_supported());
        assert!(!a.hook_events().contains(&"PreToolUse"));
        // P2 已登记两段式进程刷新候选白名单（App 主进程 + agy CLI）
        assert_eq!(a.process_names(), &["antigravity", "agy"]);
        assert!(a.skill_dirs().is_empty());
        assert!(a.plugin_dirs().is_empty());
        assert!(a.mcp_config_path().is_none());
    }

    #[test]
    fn agy_install_detection_keeps_app_and_cli_independent() {
        // 空 home/PATH 不得判已安装 CLI；只留数据目录不构成安装证据。
        let tmp = tempfile::tempdir().unwrap();
        assert!(!cli_installed_in(Some(tmp.path()), ""));
        assert!(!tmp.path().join(".gemini").exists());
    }

    #[cfg(unix)]
    #[test]
    fn agy_install_detection_requires_executable_cli_not_empty_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        assert!(
            !cli_installed_in(Some(home), ""),
            "空 home/PATH 不得判已安装 CLI"
        );
        let empty_dir = home.join(".local/bin");
        std::fs::create_dir_all(&empty_dir).unwrap();
        assert!(
            !cli_installed_in(Some(home), ""),
            "只有目录不得判已安装 CLI"
        );
        std::fs::write(empty_dir.join("agy"), "#!/bin/sh\n").unwrap();
        assert!(
            !cli_installed_in(Some(home), ""),
            "不可执行文件不得判已安装 CLI"
        );
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(empty_dir.join("agy"))
            .unwrap()
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(empty_dir.join("agy"), perms).unwrap();
        assert!(
            cli_installed_in(Some(home), ""),
            "可执行 agy 文件应识别 CLI"
        );
        // PATH 注入也独立识别
        let path_dir = home.join("pathbin");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::write(path_dir.join("agy"), "#!/bin/sh\n").unwrap();
        let mut p2 = std::fs::metadata(path_dir.join("agy"))
            .unwrap()
            .permissions();
        p2.set_mode(0o755);
        std::fs::set_permissions(path_dir.join("agy"), p2).unwrap();
        assert!(cli_installed_in(None, &path_dir.to_string_lossy()));
    }

    /// P2 任务 1：双端进程发现、Helper/短命管理命令过滤与同目录双端并行代际提取。
    #[test]
    fn agy_p2_process_discovery() {
        let same_cwd = Some(std::path::PathBuf::from("/Users/dev/project"));
        let snapshot = vec![
            // macOS App 主进程
            ProcessSnapshotItem {
                pid: 1001,
                start_time: 1_700_000_100,
                cpu_usage: 1.5,
                name: "Antigravity".into(),
                exe: Some("/Applications/Antigravity.app/Contents/MacOS/Antigravity".into()),
                cmd: vec!["/Applications/Antigravity.app/Contents/MacOS/Antigravity".into()],
                cwd: same_cwd.clone(),
            },
            // macOS Helper / Renderer / GPU / Crashpad / Updater 必须过滤
            ProcessSnapshotItem {
                pid: 1002,
                start_time: 1_700_000_101,
                cpu_usage: 0.2,
                name: "Antigravity Helper (Renderer)".into(),
                exe: Some("/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper (Renderer).app/Contents/MacOS/Antigravity Helper (Renderer)".into()),
                cmd: vec!["Antigravity Helper".into(), "--type=renderer".into()],
                cwd: same_cwd.clone(),
            },
            ProcessSnapshotItem {
                pid: 1003,
                start_time: 1_700_000_102,
                cpu_usage: 0.1,
                name: "Antigravity Helper (GPU)".into(),
                exe: Some("/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper (GPU).app/Contents/MacOS/Antigravity Helper (GPU)".into()),
                cmd: vec!["Antigravity Helper".into(), "--type=gpu-process".into()],
                cwd: same_cwd.clone(),
            },
            ProcessSnapshotItem {
                pid: 1004,
                start_time: 1_700_000_103,
                cpu_usage: 0.0,
                name: "chrome_crashpad_handler".into(),
                exe: Some("/Applications/Antigravity.app/Contents/Frameworks/Electron Framework.framework/Helpers/chrome_crashpad_handler".into()),
                cmd: vec!["chrome_crashpad_handler".into(), "--monitor-self".into()],
                cwd: same_cwd.clone(),
            },
            ProcessSnapshotItem {
                pid: 1005,
                start_time: 1_700_000_104,
                cpu_usage: 0.0,
                name: "AntigravityUpdater".into(),
                exe: Some("/Applications/Antigravity.app/Contents/Frameworks/AntigravityUpdater".into()),
                cmd: vec!["AntigravityUpdater".into()],
                cwd: same_cwd.clone(),
            },
            // Windows App 主进程 + 子进程
            ProcessSnapshotItem {
                pid: 2001,
                start_time: 1_700_000_200,
                cpu_usage: 2.0,
                name: "Antigravity.exe".into(),
                exe: Some(r"C:\Users\dev\AppData\Local\Programs\Antigravity\Antigravity.exe".into()),
                cmd: vec![r"C:\Users\dev\AppData\Local\Programs\Antigravity\Antigravity.exe".into()],
                cwd: Some(std::path::PathBuf::from(r"C:\work\repo")),
            },
            ProcessSnapshotItem {
                pid: 2002,
                start_time: 1_700_000_201,
                cpu_usage: 0.5,
                name: "Antigravity.exe".into(),
                exe: Some(r"C:\Users\dev\AppData\Local\Programs\Antigravity\Antigravity.exe".into()),
                cmd: vec![
                    r"C:\Users\dev\AppData\Local\Programs\Antigravity\Antigravity.exe".into(),
                    "--type=utility".into(),
                ],
                cwd: Some(std::path::PathBuf::from(r"C:\work\repo")),
            },
            // 手开 agy TUI 进程（与 macOS App 同目录并行）
            ProcessSnapshotItem {
                pid: 3001,
                start_time: 1_700_000_300,
                cpu_usage: 0.8,
                name: "agy".into(),
                exe: Some("/Users/dev/.local/bin/agy".into()),
                cmd: vec!["agy".into()],
                cwd: same_cwd.clone(),
            },
            // 短命管理命令必须过滤
            ProcessSnapshotItem {
                pid: 3002,
                start_time: 1_700_000_301,
                cpu_usage: 0.0,
                name: "agy".into(),
                exe: Some("/Users/dev/.local/bin/agy".into()),
                cmd: vec!["agy".into(), "usage".into()],
                cwd: same_cwd.clone(),
            },
            // 带值 flag 的参数值恰好撞名短命子命令（如 --model usage），不得误杀
            ProcessSnapshotItem {
                pid: 3007,
                start_time: 1_700_000_306,
                cpu_usage: 0.4,
                name: "agy".into(),
                exe: Some("/Users/dev/.local/bin/agy".into()),
                cmd: vec!["agy".into(), "--model".into(), "usage".into()],
                cwd: same_cwd.clone(),
            },
            ProcessSnapshotItem {
                pid: 3003,
                start_time: 1_700_000_302,
                cpu_usage: 0.0,
                name: "agy".into(),
                exe: Some("/Users/dev/.local/bin/agy".into()),
                cmd: vec!["agy".into(), "plugin".into(), "list".into()],
                cwd: same_cwd.clone(),
            },
            ProcessSnapshotItem {
                pid: 3004,
                start_time: 1_700_000_303,
                cpu_usage: 0.0,
                name: "agy".into(),
                exe: Some("/Users/dev/.local/bin/agy".into()),
                cmd: vec!["agy".into(), "mcp".into(), "list".into()],
                cwd: same_cwd.clone(),
            },
            ProcessSnapshotItem {
                pid: 3005,
                start_time: 1_700_000_304,
                cpu_usage: 0.0,
                name: "agy".into(),
                exe: Some("/Users/dev/.local/bin/agy".into()),
                cmd: vec!["agy".into(), "--help".into()],
                cwd: same_cwd.clone(),
            },
            ProcessSnapshotItem {
                pid: 3006,
                start_time: 1_700_000_305,
                cpu_usage: 0.0,
                name: "agy".into(),
                exe: Some("/Users/dev/.local/bin/agy".into()),
                cmd: vec!["agy".into(), "--version".into()],
                cwd: same_cwd.clone(),
            },
        ];

        for cmd in [
            ["agy", "acp"],
            ["agy", "--print"],
            ["agy", "-p"],
            ["agy", "remote-control"],
        ] {
            assert!(is_short_lived_cli_command(&cmd.map(String::from)));
        }
        let found = classify_process_snapshot(&snapshot);
        assert_eq!(
            found.len(),
            4,
            "只应保留 macOS App、Windows App、手开 CLI TUI 与 --model usage 的 CLI"
        );
        assert!(
            found
                .iter()
                .any(|p| p.pid == 3007 && p.form == ProcessForm::Cli),
            "agy --model usage 不得被误判为短命管理命令"
        );

        let mac_app = found
            .iter()
            .find(|p| p.pid == 1001)
            .expect("macOS App 主进程应保留");
        assert_eq!(mac_app.form, ProcessForm::App);
        assert_eq!(mac_app.start_time, 1_700_000_100);

        let win_app = found
            .iter()
            .find(|p| p.pid == 2001)
            .expect("Windows App 主进程应保留");
        assert_eq!(win_app.form, ProcessForm::App);
        assert_eq!(win_app.start_time, 1_700_000_200);

        let cli = found
            .iter()
            .find(|p| p.pid == 3001)
            .expect("手开 agy TUI 应保留");
        assert_eq!(cli.form, ProcessForm::Cli);
        assert_eq!(cli.start_time, 1_700_000_300);

        // 双端同目录并行：两条不同 form，绝不合并
        assert_eq!(mac_app.cwd, cli.cwd);
        assert_ne!(mac_app.form, cli.form);

        // P2 已启用 hook_supported 与安全默认事件集（绝不含 PreToolUse）
        let adapter = AntigravityAdapter;
        assert!(adapter.hook_supported());
        assert_eq!(adapter.hook_event_case(), HookEventCase::PascalCase);
        assert!(!adapter.hook_events().contains(&"PreToolUse"));
        assert!(adapter.hook_events().contains(&"SessionStart"));
        assert!(adapter.hook_events().contains(&"PreInvocation"));
        assert!(adapter.hook_events().contains(&"PostInvocation"));
        assert!(adapter.hook_events().contains(&"Stop"));
        // L1：空进程返回空会话
        assert!(adapter.find_sessions(&[]).is_empty());
    }

    /// B1/B2/B3/M2 端到端回归：使用隔离临时目录验证生产调用链真实产出 App/CLI 卡片、
    /// 透传 cpu_usage、读取真实 conversation_summaries.db 与 ag-statusline-*.json，并过滤跨代旧事件。
    #[test]
    fn agy_p2_find_sessions_e2e() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let events_dir = home.join(".tuvis").join("events");
        std::fs::create_dir_all(&events_dir).unwrap();

        let app_root = home.join(".gemini").join("antigravity");
        let cli_root = home.join(".gemini").join("antigravity-cli");
        std::fs::create_dir_all(&app_root).unwrap();
        std::fs::create_dir_all(&cli_root).unwrap();

        // 写入真实 conversation_summaries.db schema
        let setup_db =
            |db_path: &std::path::Path, conv_id: &str, title: &str, app_data_dir: &str| {
                let conn = rusqlite::Connection::open(db_path).unwrap();
                conn.execute_batch(
                    "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    parent_conversation_id TEXT,
                    title TEXT,
                    step_count INTEGER,
                    last_modified_time INTEGER,
                    workspace_uris TEXT,
                    status TEXT,
                    project_id TEXT,
                    not_fully_idle INTEGER,
                    killed INTEGER,
                    app_data_dir TEXT
                );",
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO conversation_summaries (
                    conversation_id, parent_conversation_id, title, step_count,
                    last_modified_time, workspace_uris, status, project_id,
                    not_fully_idle, killed, app_data_dir
                ) VALUES (?1, NULL, ?2, 3, 1700001050, '[\"file:///work/proj\"]',
                          'CASCADE_RUN_STATUS_RUNNING', 'p1', 1, 0, ?3)",
                    rusqlite::params![conv_id, title, app_data_dir],
                )
                .unwrap();
            };
        setup_db(
            &app_root.join(crate::monitor::antigravity::discovery::SUMMARY_DB_FILENAME),
            "app-conv-1",
            "App Session",
            &app_root.to_string_lossy(),
        );
        setup_db(
            &cli_root.join(crate::monitor::antigravity::discovery::SUMMARY_DB_FILENAME),
            "cli-conv-1",
            "CLI Session",
            &cli_root.to_string_lossy(),
        );

        let app_gen: u64 = 1_700_001_000;
        let cli_gen: u64 = 1_700_001_000;
        let now_ts: i64 = 1_700_001_060;

        // App Hook 事件（有效）
        std::fs::write(
            events_dir.join("app-conv-1.json"),
            serde_json::json!({
                "event": "PreInvocation",
                "ts": 1_700_001_050,
                "last_event_at": "1700001050",
                "session_id": "app-conv-1",
                "conversationId": "app-conv-1",
                "rootConversationId": "app-conv-1",
                "transcriptPath": format!("{}/brain/app-conv-1/transcript.jsonl", app_root.display()),
                "executionNum": 2
            })
            .to_string(),
        )
        .unwrap();

        // CLI Hook 事件（有效）+ 跨代旧 Stop（ts < cli_gen, executionNum=99）必须被过滤
        std::fs::write(
            events_dir.join("cli-conv-1.json"),
            serde_json::json!({
                "event": "PreInvocation",
                "ts": 1_700_001_055,
                "last_event_at": "1700001055",
                "session_id": "cli-conv-1",
                "conversationId": "cli-conv-1",
                "rootConversationId": "cli-conv-1",
                "transcriptPath": format!("{}/brain/cli-conv-1/transcript.jsonl", cli_root.display()),
                "executionNum": 5
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            events_dir.join("stale-old-gen.json"),
            serde_json::json!({
                "event": "Stop",
                "ts": 1_700_000_500,
                "last_event_at": "1700000500",
                "session_id": "stale-old-gen",
                "conversationId": "stale-old-gen",
                "rootConversationId": "stale-old-gen",
                "transcriptPath": format!("{}/brain/stale-old-gen/transcript.jsonl", cli_root.display()),
                "fullyIdle": true,
                "executionNum": 99
            })
            .to_string(),
        )
        .unwrap();

        // CLI statusLine 自然确认红灯帧
        crate::monitor::antigravity::statusline::write_statusline_frame(
            &events_dir,
            &crate::monitor::antigravity::statusline::StatusLineFrame {
                conversation_id: "cli-conv-1".into(),
                status: Some("tool_use".into()),
                cycle_mode: Some("auto".into()),
                artifact_count: None,
                tool_confirmation_pending: Some(true),
                task_count: None,
                has_running_subagent: None,
                ts: 1_700_001_056,
                generation_ts: Some(cli_gen as i64),
            },
        )
        .unwrap();

        let processes = vec![
            AgentProcess {
                pid: 1111,
                cpu_usage: 12.5,
                cwd: Some(std::path::PathBuf::from("/work/proj")),
                exe: None,
                form: ProcessForm::App,
            },
            AgentProcess {
                pid: 2222,
                cpu_usage: 7.25,
                cwd: Some(std::path::PathBuf::from("/work/proj")),
                exe: None,
                form: ProcessForm::Cli,
            },
        ];
        let mut start_times = std::collections::HashMap::new();
        start_times.insert(1111, app_gen);
        start_times.insert(2222, cli_gen);

        let sessions = find_sessions_with_roots(
            &processes,
            home,
            &events_dir,
            &start_times,
            now_ts,
            &Default::default(),
        );
        assert_eq!(
            sessions.len(),
            2,
            "生产路径应同时产出 App 与 CLI 两张卡，且过滤跨代旧卡"
        );

        let app_s = sessions
            .iter()
            .find(|s| s.form == ProcessForm::App)
            .unwrap();
        assert_eq!(app_s.pid, 1111);
        assert_eq!(
            crate::monitor::antigravity::parse_session_id(&app_s.id),
            Some((ProcessForm::App, app_gen, 1111, "app-conv-1"))
        );
        assert_eq!(app_s.cpu_usage, 12.5, "必须透传活宿主进程真实 cpu_usage");
        assert_eq!(app_s.title.as_deref(), Some("App Session"));
        assert_eq!(app_s.status, SessionStatus::Processing);

        let cli_s = sessions
            .iter()
            .find(|s| s.form == ProcessForm::Cli)
            .unwrap();
        assert_eq!(cli_s.pid, 2222);
        assert_eq!(cli_s.cpu_usage, 7.25, "必须透传活宿主进程真实 cpu_usage");
        assert_eq!(cli_s.title.as_deref(), Some("CLI Session"));
        assert_eq!(
            cli_s.status,
            SessionStatus::Waiting,
            "statusLine 确认标志必须驱动红灯"
        );
    }

    /// C6 回归：2 个活 `agy` CLI 宿主 + 1 条 CLI 会话事件（含 statusLine）→ 严格只出 1 张 CLI 卡。
    #[test]
    fn agy_p2_multi_cli_no_duplicate_card() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let events_dir = home.join(".tuvis").join("events");
        std::fs::create_dir_all(&events_dir).unwrap();
        let cli_root = home.join(".gemini").join("antigravity-cli");
        std::fs::create_dir_all(&cli_root).unwrap();

        let now_ts: i64 = 1_700_002_100;
        std::fs::write(
            events_dir.join("cli-single.json"),
            serde_json::json!({
                "event": "PreInvocation",
                "ts": 1_700_002_090,
                "last_event_at": "1700002090",
                "session_id": "cli-single",
                "conversationId": "cli-single",
                "rootConversationId": "cli-single",
                "transcriptPath": format!("{}/brain/cli-single/transcript.jsonl", cli_root.display()),
                "executionNum": 1
            })
            .to_string(),
        )
        .unwrap();

        crate::monitor::antigravity::statusline::write_statusline_frame(
            &events_dir,
            &crate::monitor::antigravity::statusline::StatusLineFrame {
                conversation_id: "cli-single".into(),
                status: Some("working".into()),
                cycle_mode: Some("auto".into()),
                artifact_count: None,
                tool_confirmation_pending: None,
                task_count: None,
                has_running_subagent: None,
                ts: 1_700_002_092,
                generation_ts: Some(1_700_002_000),
            },
        )
        .unwrap();

        let processes = vec![
            AgentProcess {
                pid: 4001,
                cpu_usage: 1.0,
                cwd: Some(std::path::PathBuf::from("/work/repo")),
                exe: None,
                form: ProcessForm::Cli,
            },
            AgentProcess {
                pid: 4002,
                cpu_usage: 2.0,
                cwd: Some(std::path::PathBuf::from("/work/repo")),
                exe: None,
                form: ProcessForm::Cli,
            },
        ];
        let mut start_times = std::collections::HashMap::new();
        start_times.insert(4001, 1_700_002_000);
        start_times.insert(4002, 1_700_002_050);

        let sessions = find_sessions_with_roots(
            &processes,
            home,
            &events_dir,
            &start_times,
            now_ts,
            &Default::default(),
        );
        assert_eq!(
            sessions.len(),
            1,
            "多开 2 个 agy 终端时同一会话严格只出 1 张卡"
        );
        assert_eq!(
            sessions[0].pid, 4001,
            "同根明确状态行优先，不把 Hook 分给后启动的进程"
        );
    }

    /// P2.1：Stop 与活动记录共用 24h 窗口。
    #[test]
    fn agy_p2_hook_event_ttl_eviction() {
        let tmp = tempfile::tempdir().unwrap();
        let events_dir = tmp.path();
        let now_ts: i64 = 1_700_100_000;

        // 新鲜活跃事件：保留
        std::fs::write(
            events_dir.join("fresh-active.json"),
            serde_json::json!({
                "event": "PreInvocation",
                "ts": now_ts - 60,
                "last_event_at": "fresh",
                "session_id": "fresh-active",
                "conversationId": "fresh-active"
            })
            .to_string(),
        )
        .unwrap();

        // 刚结束的 Stop（TTL 内）：保留
        std::fs::write(
            events_dir.join("fresh-stop.json"),
            serde_json::json!({
                "event": "Stop",
                "ts": now_ts - 30,
                "last_event_at": "fresh-stop",
                "session_id": "fresh-stop",
                "conversationId": "fresh-stop",
                "fullyIdle": true
            })
            .to_string(),
        )
        .unwrap();

        // 已结束超过 120s 的 Stop：继续留板
        std::fs::write(
            events_dir.join("old-stop.json"),
            serde_json::json!({
                "event": "Stop",
                "ts": now_ts - 130,
                "last_event_at": "old-stop",
                "session_id": "old-stop",
                "conversationId": "old-stop",
                "fullyIdle": true
            })
            .to_string(),
        )
        .unwrap();

        // 超期 24h 的旧事件：淘汰
        std::fs::write(
            events_dir.join("ancient.json"),
            serde_json::json!({
                "event": "PreInvocation",
                "ts": now_ts - 86410,
                "last_event_at": "ancient",
                "session_id": "ancient",
                "conversationId": "ancient"
            })
            .to_string(),
        )
        .unwrap();

        let kept = read_antigravity_hook_events_from(events_dir, now_ts);
        let ids: std::collections::HashSet<&str> =
            kept.iter().map(|ev| ev.session_id.as_str()).collect();
        assert!(ids.contains("fresh-active"));
        assert!(ids.contains("fresh-stop"));
        assert!(ids.contains("old-stop"), "同代 Stop 超过 120s 仍是留板依据");
        assert!(!ids.contains("ancient"), "超期旧事件必须淘汰");
    }

    #[test]
    fn agy_p2_summary_only_board_retains_seen_not_history_or_old_generation() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let events = home.join("events");
        let root = home.join(".gemini/antigravity");
        std::fs::create_dir_all(&root).unwrap();
        let db = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY, parent_conversation_id TEXT, title TEXT,
            workspace_uris TEXT, status TEXT, not_fully_idle INTEGER,
            killed INTEGER, app_data_dir TEXT, last_modified_time INTEGER
        );
        INSERT INTO conversation_summaries VALUES
            ('seen',NULL,'One',NULL,'RUNNING',1,0,'antigravity',10010),
            ('history',NULL,NULL,NULL,'IDLE',0,0,'antigravity',10011),
            ('old',NULL,NULL,NULL,'RUNNING',1,0,'antigravity',9999);",
        )
        .unwrap();
        let process = AgentProcess {
            pid: 23,
            form: ProcessForm::App,
            cpu_usage: 0.0,
            cwd: None,
            exe: None,
        };
        let roster = Default::default();
        let scan = |started, now| {
            find_sessions_with_roots(
                std::slice::from_ref(&process),
                home,
                &events,
                &[(23, started)].into(),
                now,
                &roster,
            )
        };
        let running = scan(10000, 10012);
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].status, SessionStatus::Processing);
        db.execute_batch("UPDATE conversation_summaries SET status='IDLE', not_fully_idle=0, last_modified_time=10020 WHERE conversation_id='seen'").unwrap();
        for now in [10141, 10020 + 86400] {
            let idle = scan(10000, now);
            assert_eq!(idle.len(), 1);
            assert_eq!(idle[0].id, running[0].id);
            assert_eq!(idle[0].status_uncertain, Some(false));
            assert_eq!(idle[0].status, SessionStatus::Idle);
        }
        assert!(scan(10000, 10021 + 86400).is_empty());
        db.execute_batch("UPDATE conversation_summaries SET status='RUNNING',not_fully_idle=1,last_modified_time=100000 WHERE conversation_id='seen'").unwrap();
        assert_eq!(scan(10000, 100001).len(), 1);
        assert!(scan(100002, 100003).is_empty(), "PID 复用不能继承旧卡");
    }

    #[test]
    fn agy_p2_real_board_live_step_and_preview_override_running_then_green() {
        use crate::monitor::antigravity::transcript::LOG;
        use crate::session::{SessionStatus, TurnTermination};
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let root = home.join(".gemini/antigravity");
        let events = home.join("events");
        let file = root.join("brain/demo").join(LOG);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("conversations")).unwrap();
        fs::create_dir_all(&events).unwrap();
        let now = chrono::Utc::now().timestamp();
        let gen = (now - 60) as u64;
        let db = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
        db.execute_batch("CREATE TABLE conversation_summaries(
        conversation_id TEXT PRIMARY KEY,parent_conversation_id TEXT,title TEXT,workspace_uris TEXT,
        status TEXT,not_fully_idle INTEGER,killed INTEGER,app_data_dir TEXT,last_modified_time INTEGER)").unwrap();
        db.execute("INSERT INTO conversation_summaries VALUES('demo',NULL,'Task','/work/demo','RUNNING',1,0,'antigravity',?1)",[now-5]).unwrap();
        let steps = rusqlite::Connection::open(root.join("conversations/demo.db")).unwrap();
        steps.execute_batch("CREATE TABLE steps(idx INTEGER PRIMARY KEY,step_type INTEGER,status INTEGER,metadata BLOB)").unwrap();
        let process = AgentProcess {
            pid: 27,
            form: ProcessForm::App,
            cpu_usage: 0.,
            cwd: None,
            exe: None,
        };
        let roster = Default::default();
        let scan = || {
            find_sessions_with_roots(
                std::slice::from_ref(&process),
                home,
                &events,
                &[(27, gen)].into(),
                now,
                &roster,
            )
            .pop()
            .unwrap()
        };
        // 建库可能跨秒，文件时间跟随合成步骤，避免晚于固定的扫描时刻。
        let set_step_mtime = |timestamp: i64| {
            fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(timestamp as u64),
                )
                .unwrap();
        };
        let first = serde_json::json!({"step_index":0,"type":"USER_INPUT","created_at":now-8,"status":"DONE","content":"first"});
        fs::write(&file, format!("{first}\n")).unwrap();
        set_step_mtime(now - 8);
        let s = scan();
        assert_eq!(s.status, SessionStatus::Processing);
        assert_eq!(
            s.last_message.as_deref(),
            Some("first"),
            "摘要已有标题和目录时也要补正文"
        );
        let mut sec = (now - 4) as u64;
        let mut bytes = vec![8u8];
        while sec >= 128 {
            bytes.push((sec as u8 & 127) | 128);
            sec >>= 7;
        }
        bytes.push(sec as u8);
        let mut meta = vec![10, bytes.len() as u8];
        meta.extend(bytes);
        meta.extend_from_slice(&[34, 6, 10, 4, b'i', b'd', b'-', b'1']);
        steps
            .execute("INSERT INTO steps VALUES(1,21,9,?1)", [&meta])
            .unwrap();
        let red = scan();
        assert_eq!(red.status, SessionStatus::Waiting);
        assert_eq!(red.pending_object_id.as_deref(), Some("id-1"));
        assert_eq!(
            red.status_reason.as_deref(),
            Some("tool_confirmation_pending")
        );
        assert_eq!(red.status_uncertain, Some(false));
        steps.execute_batch("UPDATE steps SET status=12").unwrap();
        let interrupted = scan();
        assert_eq!(interrupted.status, SessionStatus::Waiting);
        assert_eq!(interrupted.turn_termination, TurnTermination::Aborted);
        steps.execute_batch("UPDATE steps SET status=3").unwrap();
        let answer = serde_json::json!({"step_index":2,"type":"PLANNER_RESPONSE","created_at":now-2,"status":"DONE","content":"final answer","thinking":"secret"});
        fs::write(&file, format!("{first}\n{answer}\n")).unwrap();
        set_step_mtime(now - 2);
        fs::write(events.join("ag-app-demo.json"),serde_json::json!({
            "event":"Stop","ts":now-1,"last_event_at":"now","conversationId":"demo","session_id":"demo",
            "rootConversationId":"demo","transcriptPath":file,"terminationReason":"NO_TOOL_CALL",
            "fullyIdle":true,"continuationActive":true
        }).to_string()).unwrap();
        let green = scan();
        assert_eq!(green.status, SessionStatus::Idle);
        assert_eq!(green.status_uncertain, Some(false));
        assert_eq!(green.turn_termination, TurnTermination::Completed);
        assert_eq!(green.last_message.as_deref(), Some("final answer"));
        assert_eq!(green.last_message_role.as_deref(), Some("assistant"));
        assert_eq!(green.pending_object_id, None);
    }

    #[test]
    fn agy_p2_quick_interrupt_and_subagent_block_are_eligible_without_a_prior_card() {
        use crate::monitor::antigravity::statusline::{write_statusline_frame, StatusLineFrame};
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let events = home.join("events");
        fs::create_dir_all(&events).unwrap();
        let root = home.join(".gemini/antigravity-cli");
        fs::create_dir_all(&root).unwrap();
        let conn = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
        conn.execute_batch("CREATE TABLE conversation_summaries(conversation_id TEXT PRIMARY KEY,parent_conversation_id TEXT,title TEXT,workspace_uris TEXT,status TEXT,not_fully_idle INTEGER,killed INTEGER,app_data_dir TEXT,last_modified_time INTEGER);
            INSERT INTO conversation_summaries VALUES('child','main',NULL,NULL,'IDLE',0,0,'antigravity-cli',104),('main',NULL,'Root',NULL,'IDLE',0,0,'antigravity-cli',104)").unwrap();
        let proc = AgentProcess {
            pid: 31,
            form: ProcessForm::Cli,
            cpu_usage: 0.,
            cwd: None,
            exe: None,
        };
        let scan = || {
            find_sessions_with_roots(
                std::slice::from_ref(&proc),
                home,
                &events,
                &[(31, 100)].into(),
                120,
                &Default::default(),
            )
        };
        let stop = |id: &str, parent: &str, termination: &str, ts: i64| {
            fs::write(events.join(format!("ag-cli-{id}.json")),serde_json::json!({
                "event":"Stop","terminationReason":termination,"fullyIdle":true,"ts":ts,"last_event_at":"now",
                "session_id":id,"conversationId":id,"rootConversationId":parent,"transcriptPath":root.join("brain").join(id).join("transcript.jsonl")
            }).to_string()).unwrap();
        };
        stop("quick", "quick", "USER_CANCELED", 109);
        let first = scan();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].status, SessionStatus::Waiting);
        assert_eq!(first[0].status_reason.as_deref(), Some("stop_cancelled"));
        fs::remove_file(events.join("ag-cli-quick.json")).unwrap();
        stop("main", "main", "NO_TOOL_CALL", 105);
        let frame = |id: &str, status: &str, ts: i64| {
            write_statusline_frame(
                &events,
                &StatusLineFrame {
                    conversation_id: id.into(),
                    status: Some(status.into()),
                    cycle_mode: Some("plan".into()),
                    artifact_count: None,
                    tool_confirmation_pending: None,
                    task_count: None,
                    has_running_subagent: None,
                    ts,
                    generation_ts: Some(100),
                },
            )
            .unwrap();
        };
        frame("main", "idle", 106);
        frame("child", "reviewing", 110);
        let blocked = scan();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].id, "agy:cli:100:31:main");
        assert_eq!(blocked[0].status, SessionStatus::Waiting);
        assert_eq!(
            blocked[0].status_reason.as_deref(),
            Some("subagent_plan_reviewing")
        );
        frame("child", "idle", 111);
        assert_eq!(scan()[0].status, SessionStatus::Idle);
        stop("child", "main", "ERROR", 112);
        assert_eq!(
            scan()[0].status_reason.as_deref(),
            Some("subagent_stop_error")
        );

        // 主会话新一轮没有新的 SessionStart，子错误文件仍在。
        conn.execute_batch("ALTER TABLE conversation_summaries ADD COLUMN last_user_input_time INTEGER;
            UPDATE conversation_summaries SET last_user_input_time=113,last_modified_time=114,status='RUNNING',not_fully_idle=1 WHERE conversation_id='main'").unwrap();
        frame("main", "working", 114);
        assert_eq!(scan()[0].status, SessionStatus::Processing);
        stop("main", "main", "NO_TOOL_CALL", 115);
        frame("main", "idle", 116);
        conn.execute_batch("UPDATE conversation_summaries SET last_modified_time=115,status='IDLE',not_fully_idle=0 WHERE conversation_id='main'").unwrap();
        let finished = scan().pop().unwrap();
        assert_eq!(finished.status, SessionStatus::Idle);
        assert_eq!(finished.status_uncertain, Some(false));
        // 旧库无 last_user_input_time 时从 transcript 恢复同一边界，助手回复不会覆盖。
        conn.execute_batch("UPDATE conversation_summaries SET last_user_input_time=NULL")
            .unwrap();
        let path = root
            .join("brain/main")
            .join(crate::monitor::antigravity::transcript::LOG);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path,concat!(
            "{\"type\":\"USER_INPUT\",\"step_index\":5,\"status\":\"DONE\",\"created_at\":113,\"content\":\"next\"}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"step_index\":6,\"status\":\"DONE\",\"created_at\":115,\"content\":\"answer\"}\n"
        )).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(115))
            .unwrap();
        let via_log = scan().pop().unwrap();
        assert_eq!(via_log.last_message.as_deref(), Some("answer"));
        assert_eq!(via_log.status, SessionStatus::Idle);
    }

    #[test]
    fn agy_p2_second_terminal_does_not_steal_existing_root() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let events = home.join("events");
        let mut processes = vec![AgentProcess {
            pid: 1,
            cpu_usage: 1.0,
            cwd: None,
            exe: None,
            form: ProcessForm::Cli,
        }];
        let starts = [(1, 100), (2, 200)].into();
        let roster = Default::default();
        let sample = |event: &str, ts, hosts: &[AgentProcess]| {
            let raw = serde_json::json!({
                "hookEventName": event, "conversationId": "same", "fullyIdle": event == "Stop",
                "transcriptPath": "/test/.gemini/antigravity-cli/brain/same/.system_generated/logs/transcript.jsonl",
            });
            let parsed = crate::monitor::hook_listener::parse_hook_stdin(&raw.to_string()).unwrap();
            crate::monitor::hook_listener::write_event_file(&events, &parsed, ts).unwrap();
            find_sessions_with_roots(hosts, home, &events, &starts, ts + 2, &roster)
        };
        assert_eq!(sample("SessionStart", 110, &processes).len(), 1);
        processes.push(AgentProcess {
            pid: 2,
            cpu_usage: 1.0,
            cwd: None,
            exe: None,
            form: ProcessForm::Cli,
        });
        for (event, ts) in [("PreInvocation", 220), ("Stop", 230)] {
            let cards = sample(event, ts, &processes);
            assert_eq!(cards.len(), 1);
            assert_eq!(cards[0].pid, 1);
        }
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;
    use launch::{classify, register_delivery, Launch::*};

    fn cli(name: &str, args: &str) -> ProcessSnapshotItem {
        ProcessSnapshotItem {
            pid: 873421,
            start_time: 12345,
            cpu_usage: 0.0,
            name: name.into(),
            exe: Some(name.into()),
            cmd: std::iter::once(name)
                .chain(args.split_whitespace())
                .map(String::from)
                .collect(),
            cwd: Some("sample".into()),
        }
    }

    #[test]
    fn agy_p4_t02_classify() {
        for name in ["agy", "agy.exe"] {
            for (args, expected) in [
                ("", Default),
                ("--add-dir project acp", Other),
                ("--model usage", Default),
                ("--prompt-interactive=hi", Default),
                ("-i --help", Default),
                ("-i --type=renderer", Default),
                ("--model --server", Default),
                ("--server", Shared),
                ("--server --remote-control", Other),
                ("--remote-control --server", Other),
                ("--no-server --remote-control", Independent),
                ("--remote-control --no-server", Independent),
                ("--server --model --remote-control", Shared),
                ("--remote-control --model=--server", Default),
                ("--no-server", Independent),
                ("server run", Other),
                ("server status", Other),
                ("models", Other),
                ("--prompt=x", Other),
                ("--print=x", Other),
                ("--hub", Other),
                ("remote-control status", Other),
                ("acp", Other),
                ("--remote-agent", Other),
                ("agentview", AgentView),
                ("agentview sample --needs-you", AgentView),
                ("--no-server agentview", Independent),
                ("agentview a b", Other),
                ("--server --no-server", Other),
                ("--no-server --server", Other),
                ("--server=false", Other),
                ("--unknown", Other),
                ("--settings", Other),
                ("--model=", Other),
                ("--mode unknown", Other),
                ("--continue --conversation a", Other),
                // R4 Task 05：完整投递形态独立标记为 DeliveryShape，不作为手开业务原窗上板。
                (
                    "--server --conversation a --prompt-interactive hi",
                    DeliveryShape,
                ),
            ] {
                let item = cli(name, args);
                assert_eq!(classify(&item.cmd[1..]), expected, "{name} {args}");
                assert_eq!(
                    is_cli_tui_process(&item),
                    expected != Other && expected != DeliveryShape,
                    "{name} {args}"
                );
            }
        }
    }

    #[test]
    fn agy_p4_t02_delivery_generation() {
        let a = ProcessSnapshotItem {
            pid: 873430,
            ..cli("agy", "--server --conversation a -i hello")
        };
        let b = ProcessSnapshotItem {
            pid: a.pid + 1,
            ..a.clone()
        };
        let next = ProcessSnapshotItem {
            start_time: a.start_time + 1,
            ..a.clone()
        };
        let guard = register_delivery(a.pid, a.start_time);
        let duplicate = register_delivery(a.pid, a.start_time);
        drop(guard);
        let found = classify_process_snapshot(&[a.clone(), b]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pid, a.pid + 1);
        assert!(is_cli_tui_process(&next));
        let _new = register_delivery(next.pid, next.start_time);
        drop(duplicate);
        assert!(is_cli_tui_process(&a));
        assert!(!is_cli_tui_process(&next));
    }
}

#[cfg(test)]
mod legacy_events_tests;
