// SessionWatcher：500ms 轮询扫描总线版本，版本变化时对快照 diff → broadcast
// （跃迁判定唯一去重点）。watcher 不自行扫描——扫描归 adapter::scan_bus 单线程
// 消费者（SSE/推送/桌面通知）只收边沿事件，不独立去重

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use once_cell::sync::Lazy;
use tokio::sync::broadcast;

#[cfg(windows)]
use crate::session::AgentType;
use crate::session::{Session, SessionStatus};

/// 事件通道容量（broadcast 语义：消费者滞后超容量时丢最旧事件——宁可缺边沿也不阻塞
/// watcher 生产；SSE 首帧全量快照可校正状态）
pub const EVENT_CHANNEL_CAPACITY: usize = 64;

/// 版本轮询周期：只读一次原子量，代价可忽略；实际出卡节奏由扫描总线的节拍决定
/// （watcher 自身不再是扫描者，故此处不设扫描周期）
const VERSION_POLL: Duration = Duration::from_millis(500);

/// 跃迁事件（wire 形状 = 移动端契约，评审 Important 1 修复）：字段一律 camelCase
/// 序列化（与 Session 同款 rename_all）——Task 6 前端按 ev.sessionId / ev.agentType /
/// ev.projectName / ev.lastMessage 读取，snake_case 会静默 undefined
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionEvent {
    pub session_id: String,
    pub agent_type: String,
    pub from: String,
    pub to: String,
    pub project_name: String,
    pub last_message: Option<String>,
    /// 与目标状态同一帧的判态信息。旧事件缺席时不能沿用上一对象的原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_object_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_uncertain: Option<bool>,
    /// 「跃迁由子 agent 活动引发」打标（T4 F2b / 决策 4）：取 curr 会话的
    /// `flap_from_subagent_activity`——移动端 Board 横幅/提示音/振动入口按本字段
    /// 默认静默（桌面端经 /sessions 快照的同名字段消费，两路同一权威源）
    pub flap_from_subagent_activity: bool,
    /// DSH 实例归属（H04 审查 I4②）：取 curr 会话的 `dsh_instance_id`——多宿主
    /// 下同名/同 ID 会话不串；None（非 DSH / 未核验）时整个键缺席（wire 兼容）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dsh_instance_id: Option<String>,
    /// 跃迁产生时冻结的窗口进程创建时刻（Windows FILETIME，100ns 单位）。
    /// 只给 OpenCode 扫描行赋值；消费侧不得按 pid 重查当前进程补齐旧事件。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_creation: Option<u64>,
    /// 跃迁所属进程（扫描行的 pid）。看板据此判原生窗口的进程代际：只按 SID 记
    /// 「见过窗口」会把同 SID 的新终端跃迁误吞。
    pub pid: Option<u32>,
    /// 产生该跃迁的目标扫描快照版本；未知时不伪造。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_version: Option<u64>,
    /// 时钟字段（仅 UI 展示/排序消费；**不参与任何闸门判定**——墙钟可回拨，
    /// D24 自动接力闸门只信 [`Self::scan_epoch`] 的扫描纪元）
    pub ts: i64,
    /// 产生该跃迁的**扫描启动纪元**（`scan_bus::Snapshot.epoch`，即 `diff_transitions`
    /// 的 `prev/curr` 数据所属快照）。D24 自动接力闸门的唯一新旧判据：该值在
    /// **diff 时**由调用方传入（watcher 传 `snap.epoch`），绝不在广播时补打——
    /// watcher 持旧快照被挂起后再广播，旧事件仍是旧纪元，不能冒充新证据。
    /// 0 = 无纪元信息（手工构造 / 旧版本 wire 回放）：不能推进已有派发记忆的闸门。
    /// `#[serde(default)]` 保持 wire 兼容：消费端忽略该字段无影响。
    #[serde(default)]
    pub scan_epoch: u64,
    /// **R03-4（Major A）：产生该跃迁的会话 pid**，与 `scan_epoch` **同源**——都在
    /// `diff_transitions` 的同一轮迭代里从**同一份快照**的同一个 `Session` 取出。
    ///
    /// 语义：`0` = 无身份（手工构造 / 旧 wire 回放 / 该会话当时没有 pid）。屏障推进
    /// 只接受 `source_pid != 0 && source_pid == barrier.target_pid`——**不得**在消费
    /// 时另取一份快照的 pid 来「补齐」（那会让旧事件借当前 pid 推进屏障）。
    #[serde(default)]
    pub source_pid: u32,
}

/// 事件通道单例槽：通道全进程唯一（RemoteState 装配与扫描循环共用同一 sender）
static EVENT_TX: OnceLock<broadcast::Sender<TransitionEvent>> = OnceLock::new();

/// 扫描循环句柄槽（评审 Minor ③：对齐 SERVER_HANDLE 的 `Mutex<Option<JoinHandle>>` +
/// 完成自愈——Once 的闭包 panic 会把闩**永久中毒**，之后所有 start 调用都 panic，
/// watcher 再也起不来；句柄式在任务结束（panic / abort / runtime 停机）后由
/// is_finished 判定为死，允许重建自愈）
static LOOP_HANDLE: Lazy<Mutex<Option<tauri::async_runtime::JoinHandle<()>>>> =
    Lazy::new(|| Mutex::new(None));

/// 事件 sender（幂等：首次调用建通道，之后恒返回同一 sender），**不启动**扫描循环。
/// RemoteState.watcher_tx 装配用：即便服务器从未启动成功也不会遗留后台扫描
pub fn event_sender() -> broadcast::Sender<TransitionEvent> {
    channel_at(&EVENT_TX)
}

/// 通道幂等创建内核（可测核心，无全局依赖）
fn channel_at(
    slot: &OnceLock<broadcast::Sender<TransitionEvent>>,
) -> broadcast::Sender<TransitionEvent> {
    slot.get_or_init(|| broadcast::channel(EVENT_CHANNEL_CAPACITY).0)
        .clone()
}

pub struct SessionWatcher;

impl SessionWatcher {
    /// 启动 watcher 循环（500ms 轮询扫描总线版本），返回事件 broadcast sender
    /// （与 event_sender 同一通道）。
    /// 幂等：循环存活期间重复调用复用既有任务、不重复 spawn（见 LOOP_HANDLE）。
    /// 调用点必须在**服务器实际监听成功后**（serve 内 bind 之后）；绑定失败不留后台循环。
    pub fn start() -> broadcast::Sender<TransitionEvent> {
        let mut h = LOOP_HANDLE.lock().unwrap();
        start_with(&EVENT_TX, &mut h, |tx| {
            // 见 M2 SERVER_HANDLE 同款裁决（remote/mod.rs）：裸 tokio::spawn 在无
            // runtime 上下文的线程上 panic（no reactor running），
            // tauri::async_runtime::spawn 内部先 enter 再 spawn，任意线程可用
            tauri::async_runtime::spawn(watch_loop(tx))
        })
    }
}

/// 循环句柄存活判定（纯函数，对齐 remote::handle_is_live）：存在且任务未结束才算活。
/// 已完成（任务退出 / panic 结束 / abort）视为不存在，允许重新 spawn 自愈
fn loop_handle_is_live(h: &Option<tauri::async_runtime::JoinHandle<()>>) -> bool {
    h.as_ref()
        .map(|jh| !jh.inner().is_finished())
        .unwrap_or(false)
}

/// 启动内核（可测核心，通道槽 / 句柄槽 / spawn 全注入）：通道幂等创建 + 循环存活期间
/// 只 spawn 一次；已结束的旧句柄（任务退出 / panic）取走重建，自愈对齐 remote::start_server_core
fn start_with(
    tx_slot: &OnceLock<broadcast::Sender<TransitionEvent>>,
    handle_slot: &mut Option<tauri::async_runtime::JoinHandle<()>>,
    spawn: impl FnOnce(broadcast::Sender<TransitionEvent>) -> tauri::async_runtime::JoinHandle<()>,
) -> broadcast::Sender<TransitionEvent> {
    let tx = channel_at(tx_slot);
    if loop_handle_is_live(handle_slot) {
        return tx; // 循环存活：幂等复用
    }
    *handle_slot = None; // 自愈：取走已完成（或本就为空）的旧句柄
    *handle_slot = Some(spawn(tx.clone()));
    tx
}

/// 循环主体：纯消费者——500ms 读一次扫描总线版本号，版本变化才 diff 共享快照并广播。
/// 不再自行扫描（扫描归 adapter::scan_bus），本循环里没有阻塞重活，无需 spawn_blocking。
async fn watch_loop(tx: broadcast::Sender<TransitionEvent>) {
    let mut prev: Vec<Session> = Vec::new();
    // 与 `prev` **同一时刻冻结**的 pid→创建时刻。比较两代际时各用各的，
    // 绝不能在消费时按当前 pid 重新解释旧快照的行。
    let mut prev_creations: HashMap<u32, u64> = HashMap::new();
    let mut last_version = 0u64;
    loop {
        tokio::time::sleep(VERSION_POLL).await;
        // 零订阅者：不 diff、不保留基线（恢复订阅后从当前快照重建，不再为历史
        // 状态刷一轮伪跃迁）；版本号照常推进，避免恢复订阅后做无谓的重放
        if tx.receiver_count() == 0 {
            prev.clear();
            prev_creations.clear();
            last_version = crate::adapter::scan_bus::version();
            continue;
        }
        let v = crate::adapter::scan_bus::version();
        if v == last_version {
            continue;
        }
        // 唤醒版本只作提示；版本和内容必须来自同一份已发布快照。
        let Some(snap) = crate::adapter::scan_bus::snapshot() else {
            continue;
        };
        if snap.version == last_version {
            continue;
        }
        last_version = snap.version;
        // 身份在扫描行产生时已冻结，随快照一路传到这里。之后旧事件可能迟到、
        // pid 也可能已被复用，消费侧只读快照自带值，绝不重查当前 pid。
        #[cfg(windows)]
        let creations = snap.window_creations.clone();
        #[cfg(not(windows))]
        let creations = HashMap::new();
        for e in diff_transitions_at_version(
            &prev,
            &snap.data.sessions,
            now_ms(),
            &prev_creations,
            &creations,
            snap.version,
            snap.epoch,
            &snap.relay_observations,
        ) {
            // 订阅者可能在两轮之间断开（send 返回 Err）：正常，忽略
            let _ = tx.send(e);
        }
        prev = snap.data.sessions.clone();
        prev_creations = creations;
    }
}

/// 生产时钟（毫秒）
fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 纯函数：快照 diff → 边沿事件（可单测；去重唯一来源）。
/// 语义（控制者裁决 2026-09-15，对简报的修订）：**只对 prev 中已存在且状态变化的会话
/// 发事件**——新增会话（prev 无）不发（新卡由全量快照自然呈现，事件语义是「状态变化」；
/// 也避免服务开启瞬间给全部在跑会话刷一轮伪跃迁）。
/// 以工具、会话 id 和 DSH 实例共同定位，避免同名会话覆盖彼此的基线。
/// `now` 由调用方注入毫秒时间戳（生产 = now_ms；测试注入固定值做确定性断言）；
/// `scan_epoch` = 产生本次 diff 的快照**启动纪元**（生产 = `snap.epoch`）——**必须
/// 在 diff 时传入**，不得广播时补打（D24 闸门只信事件归属的扫描纪元，watcher 持
/// 旧快照被挂起后恢复广播也不会让旧事件冒充新证据）。
pub fn diff_transitions(
    prev: &[Session],
    curr: &[Session],
    now: i64,
    prev_creations: &HashMap<u32, u64>,
    creations: &HashMap<u32, u64>,
    scan_epoch: u64,
) -> Vec<TransitionEvent> {
    diff_transitions_with_relay(prev, curr, now, prev_creations, creations, scan_epoch, &[])
}

/// 与扫描快照同时提供的回合观察一起产生事件；观察只做唤醒线索，不直接放队列。
pub fn diff_transitions_with_relay(
    prev: &[Session],
    curr: &[Session],
    now: i64,
    #[allow(unused_variables)] prev_creations: &HashMap<u32, u64>,
    #[allow(unused_variables)] creations: &HashMap<u32, u64>,
    scan_epoch: u64,
    relay_observations: &[crate::adapter::scan_bus::RelayObservation],
) -> Vec<TransitionEvent> {
    // 键取 (工具, 会话 id, DSH 实例)：审查 I4②——多实例下同名/同 ID 会话不串
    // （实例归属变化视为不同卡，不发伪跃迁；非 DSH 恒 None 不影响既有键）。
    let prev_map: HashMap<(&'static str, &str, Option<&str>), &Session> = prev
        .iter()
        .map(|s| {
            (
                (
                    s.agent_type.tool_id(),
                    s.id.as_str(),
                    s.dsh_instance_id.as_deref(),
                ),
                s,
            )
        })
        .collect();
    curr.iter()
        .filter_map(|c| {
            let p = prev_map.get(&(
                c.agent_type.tool_id(),
                c.id.as_str(),
                c.dsh_instance_id.as_deref(),
            ))?;
            // **Task 7**：前后两份快照各用自己冻结的代际比较。同一 (工具, 会话) 的
            // pid 在两次扫描之间被复用（同 pid、不同创建时刻）时，这是**新进程的
            // 新行**，不是旧行的状态跃迁——按跃迁下发会把旧代际的最后状态糊到新卡上。
            #[cfg(windows)]
            if c.agent_type == AgentType::OpenCode
                && prev_creations.get(&p.pid).copied() != creations.get(&c.pid).copied()
            {
                return None;
            }
            let status_changed = p.status != c.status;
            let pending_object_changed = p.status == SessionStatus::Waiting
                && c.status == SessionStatus::Waiting
                && c.pending_object_id.is_some()
                && p.pending_object_id != c.pending_object_id;
            // 灰灯恢复时枚举可能不变。连续红灯也可能从审批变为无对象的中断。
            let confirmed_change = c.agent_type == crate::session::AgentType::Antigravity
                && (p.status_uncertain == Some(true)
                    || (c.status == SessionStatus::Waiting && p.status_reason != c.status_reason));
            if status_changed || pending_object_changed || confirmed_change {
                // 灰灯只通过快照纠偏。不能把 CLI Stop 待核对的 Processing 当作已重新执行。
                if c.status_uncertain == Some(true) {
                    return None;
                }
                // 观察与卡片同属一份快照；矛盾时只发降级快照，不制造归属事件。
                if relay_observations.iter().any(|observation| {
                    observation.session_id == c.id
                        && observation.agent_type == c.agent_type.tool_id()
                        && (observation.status != c.status
                            || observation.termination != c.turn_termination)
                }) {
                    return None;
                }
                Some(TransitionEvent {
                    session_id: c.id.clone(),
                    agent_type: c.agent_type.tool_id().to_string(),
                    from: status_wire(&p.status),
                    to: status_wire(&c.status),
                    project_name: c.project_name.clone(),
                    last_message: c.last_message.clone(),
                    status_reason: c.status_reason.clone(),
                    pending_object_id: c.pending_object_id.clone(),
                    status_uncertain: c.status_uncertain,
                    flap_from_subagent_activity: c.flap_from_subagent_activity,
                    dsh_instance_id: c.dsh_instance_id.clone(),
                    #[cfg(windows)]
                    window_creation: (c.agent_type == AgentType::OpenCode)
                        .then(|| creations.get(&c.pid).copied())
                        .flatten(),
                    #[cfg(not(windows))]
                    window_creation: None,
                    pid: Some(c.pid),
                    snapshot_version: None,
                    ts: now,
                    scan_epoch,
                    // R03-4（Major A）：与 scan_epoch 同一份快照、同一个会话取 pid
                    source_pid: c.pid,
                })
            } else {
                None
            }
        })
        .collect()
}

/// 使用目标快照自身版本标注本轮产生的每条边沿。
#[allow(clippy::too_many_arguments)]
pub fn diff_transitions_at_version(
    prev: &[Session],
    curr: &[Session],
    now: i64,
    prev_creations: &HashMap<u32, u64>,
    creations: &HashMap<u32, u64>,
    version: u64,
    scan_epoch: u64,
    relay_observations: &[crate::adapter::scan_bus::RelayObservation],
) -> Vec<TransitionEvent> {
    let mut events = diff_transitions_with_relay(
        prev,
        curr,
        now,
        prev_creations,
        creations,
        scan_epoch,
        relay_observations,
    );
    for event in &mut events {
        event.snapshot_version = Some(version);
    }
    events
}

/// 状态 wire 字符串（serde 单源）：SessionStatus 带 `#[serde(rename_all = "lowercase")]`，
/// 其 serde 序列化即 wire 形态（与 /sessions 快照的 status 字段同一路径，前端
/// src/types/session.ts 的 SessionStatus 联合类型消费）。
/// 不用 `format!("{:?}", variant).to_lowercase()`：那是「变体名小写 == wire 字符串」的
/// 隐式约定（先例警告与穷尽 match 先例见 session/model.rs:20 的 tool_id 注释）
fn status_wire(s: &SessionStatus) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| {
            // 理论不可达（C 风格枚举 + derive(Serialize) 必产出 String）：防御性降级为
            // 空串而非 panic——watcher 循环不得因单个事件构造异常而中断
            log::warn!("SessionStatus 序列化未产出字符串，事件状态字段降级为空");
            String::new()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use crate::session::{AgentType, ProcessForm};

    fn session(id: &str, status: SessionStatus, project: &str) -> Session {
        Session {
            id: id.into(),
            agent_type: AgentType::Claude,
            project_name: project.into(),
            project_path: String::new(),
            title: None,
            git_branch: None,
            github_url: None,
            status,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
            pending_object_id: None,
            status_uncertain: None,
            status_reason: None,
        }
    }

    fn ev(id: &str) -> TransitionEvent {
        TransitionEvent {
            pid: Some(1),
            window_creation: None,
            session_id: id.into(),
            agent_type: "claude".into(),
            from: "idle".into(),
            to: "processing".into(),
            project_name: "p".into(),
            last_message: None,
            status_reason: None,
            pending_object_id: None,
            status_uncertain: None,
            flap_from_subagent_activity: false,
            dsh_instance_id: None,
            snapshot_version: None,
            ts: 1,
            scan_epoch: 0,
            source_pid: 0,
        }
    }

    /// T4 F2b：跃迁事件携带当前会话的子 agent 活动打标（取 curr 会话的值）——
    /// 移动端 Board 的静默门按该字段默认静默（决策 4：后端判定、前端只消费布尔）
    #[test]
    fn diff_carries_flap_tag_from_curr_session() {
        let prev = session("a", SessionStatus::Processing, "p");
        let mut curr = session("a", SessionStatus::Idle, "p");
        curr.flap_from_subagent_activity = true;
        let events = diff_transitions(&[prev], &[curr], 1, &HashMap::new(), &HashMap::new(), 11);
        assert_eq!(events.len(), 1);
        assert!(
            events[0].flap_from_subagent_activity,
            "跃迁事件必须携带 curr 会话的打标值"
        );
        // wire 键 camelCase（移动端契约，与 Session 同款 rename_all）
        let v = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(v["flapFromSubagentActivity"], true);
        assert!(v.get("flap_from_subagent_activity").is_none());
        // 未打标会话 → false 原样透传
        let prev = session("b", SessionStatus::Processing, "p");
        let curr = session("b", SessionStatus::Idle, "p");
        let events = diff_transitions(&[prev], &[curr], 1, &HashMap::new(), &HashMap::new(), 11);
        assert!(!events[0].flap_from_subagent_activity);
    }

    /// 同一次目标扫描中不同卡的跃迁都必须携带该扫描的版本。
    #[test]
    fn transitions_from_same_scan_include_snapshot_version_for_each_card() {
        let prev = vec![
            session("a", SessionStatus::Idle, "p1"),
            session("b", SessionStatus::Idle, "p2"),
        ];
        let curr = vec![
            session("a", SessionStatus::Waiting, "p1"),
            session("b", SessionStatus::Processing, "p2"),
        ];
        let events = diff_transitions_at_version(
            &prev,
            &curr,
            12345,
            &HashMap::new(),
            &HashMap::new(),
            41,
            17,
            &[],
        );
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].session_id, "a");
        assert_eq!(events[1].session_id, "b");
        for event in &events {
            let value = serde_json::to_value(event).unwrap();
            assert_eq!(value["snapshotVersion"].as_u64(), Some(41));
            assert_eq!(event.scan_epoch, 17);
            assert_eq!(event.pid, Some(event.source_pid));
            assert!(value.get("snapshot_version").is_none());
        }
    }

    /// 控制者裁决（2026-09-15，对简报的修订）：新增会话**不产生**跃迁事件——
    /// 事件语义是「状态变化」，新卡由全量快照自然呈现。故 c 不再计入 events
    #[test]
    fn diff_emits_only_state_changes() {
        let prev = vec![
            session("a", SessionStatus::Processing, "p1"),
            session("b", SessionStatus::Idle, "p2"),
        ];
        let curr = vec![
            session("a", SessionStatus::Waiting, "p1"), // changed → emit
            session("b", SessionStatus::Idle, "p2"),    // same → skip
            session("c", SessionStatus::Processing, "p3"), // new → skip（裁决）
        ];
        let events = diff_transitions(&prev, &curr, 12345, &HashMap::new(), &HashMap::new(), 42);
        assert_eq!(
            events.len(),
            1,
            "仅 a（状态变化）触发事件；b 同态、c 新增均不发"
        );
        assert_eq!(events[0].session_id, "a");
        assert_eq!(events[0].from, "processing");
        assert_eq!(events[0].to, "waiting");
        assert_eq!(
            events[0].agent_type, "claude",
            "agent_type 用 tool_id() 穷尽映射"
        );
        assert_eq!(events[0].project_name, "p1");
        assert_eq!(events[0].ts, 12345, "ts 必须原样采用注入时钟");
        assert_eq!(
            events[0].scan_epoch, 42,
            "scan_epoch 必须原样采用 diff 时传入的快照纪元"
        );
    }

    #[test]
    fn diff_no_change_no_event() {
        let prev = vec![session("a", SessionStatus::Idle, "p")];
        let curr = vec![session("a", SessionStatus::Idle, "p")];
        assert!(diff_transitions(&prev, &curr, 1, &HashMap::new(), &HashMap::new(), 1).is_empty());
    }

    /// 显式锁定「新增不发事件」语义（控制者裁决⑤）：首轮空基线、已有会话旁新增、
    /// 消失会话三个场景均不得产生事件
    #[test]
    fn diff_skips_new_sessions() {
        // 首轮基线为空（watcher 冷启动）：全部当前会话都是"新增"→ 零事件，
        // 否则服务开启瞬间会给所有在跑会话刷一轮伪跃迁
        let first = vec![session("a", SessionStatus::Processing, "p1")];
        assert!(
            diff_transitions(&[], &first, 1, &HashMap::new(), &HashMap::new(), 1).is_empty(),
            "空基线首轮不得产生事件"
        );
        // 已有基线旁出现新会话 → 只发既有会话的变化，新会话不发
        let prev = vec![session("a", SessionStatus::Idle, "p1")];
        let curr = vec![
            session("a", SessionStatus::Waiting, "p1"),
            session("new", SessionStatus::Processing, "p9"),
        ];
        let events = diff_transitions(&prev, &curr, 1, &HashMap::new(), &HashMap::new(), 1);
        assert_eq!(events.len(), 1, "仅既有会话 a 的变化计事件");
        assert_eq!(events[0].session_id, "a");
        // 会话从当前快照消失（进程退出）→ 不产生事件（diff 只遍历 curr）
        assert!(
            diff_transitions(&prev, &[], 1, &HashMap::new(), &HashMap::new(), 1).is_empty(),
            "消失会话不产生事件（当前快照已无该会话）"
        );
    }

    /// 状态 wire 字符串与前端 SessionStatus 联合类型（src/types/session.ts）一致：
    /// 全变体枚举断言，serde rename 漂移即刻变红
    #[test]
    fn status_wire_matches_frontend_union() {
        for (s, want) in [
            (SessionStatus::Waiting, "waiting"),
            (SessionStatus::Processing, "processing"),
            (SessionStatus::Thinking, "thinking"),
            (SessionStatus::Compacting, "compacting"),
            (SessionStatus::Idle, "idle"),
            (SessionStatus::Finished, "finished"),
        ] {
            assert_eq!(
                status_wire(&s),
                want,
                "wire 字符串必须与前端 SessionStatus 联合类型逐字一致"
            );
        }
    }

    /// 事件 wire 形状锁定（评审 Important 1）：Task 6 前端按 camelCase 读
    /// ev.sessionId / ev.agentType / ev.projectName / ev.lastMessage——若仍是 snake_case，
    /// 这些字段会静默 undefined（横幅工具/项目/消息预览全空）。与 Session 同款 rename_all
    #[test]
    fn transition_event_serializes_camel_case() {
        let mut e = ev("s1");
        e.last_message = Some("hello".into());
        let v = serde_json::to_value(&e).unwrap();
        let obj = v.as_object().unwrap();
        for k in [
            "sessionId",
            "agentType",
            "projectName",
            "lastMessage",
            "from",
            "to",
            "flapFromSubagentActivity",
            "pid",
            "ts",
            "scanEpoch",
            "sourcePid",
        ] {
            assert!(obj.contains_key(k), "缺少 camelCase 键 {k}：{obj:?}");
        }
        for k in [
            "session_id",
            "agent_type",
            "project_name",
            "last_message",
            "flap_from_subagent_activity",
        ] {
            assert!(
                !obj.contains_key(k),
                "不得出现 snake_case 键 {k}（前端契约 camelCase）"
            );
        }
        assert_eq!(v["sessionId"], "s1");
        assert_eq!(v["lastMessage"], "hello");
        assert_eq!(v["from"], "idle");
        assert_eq!(v["to"], "processing");
        assert!(
            v.get("windowCreation").is_none(),
            "非 OpenCode 旧事件 wire 不变"
        );
    }

    /// Windows 冻结身份：事件产生时记录 OpenCode 进程创建时刻；不同代际即使
    /// sessionId/pid 相同，携带的 windowCreation 也必须不同。消费侧不得重查 pid。
    #[cfg(windows)]
    #[test]
    #[cfg(windows)]
    fn diff_freezes_opencode_window_creation_from_captured_scan() {
        use crate::session::AgentType as SessionAgentType;
        let mut prev = session("same", SessionStatus::Idle, "p");
        prev.agent_type = SessionAgentType::OpenCode;
        let mut curr = session("same", SessionStatus::Waiting, "p");
        curr.agent_type = SessionAgentType::OpenCode;
        let creations = HashMap::from([(1u32, 133700000000000000u64)]);

        // 同一进程代际（前后两次扫描都读到同一创建时刻）⇒ 正常下发状态跃迁。
        let events = diff_transitions(&[prev], &[curr], 42, &creations, &creations, 1);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].window_creation, Some(133700000000000000));
        let wire = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(wire["windowCreation"], 133700000000000000u64);
        assert!(wire.get("window_creation").is_none());

        // **同代事件保存原身份**：前后两次扫描标题到同一创建时刻，跃迁照常下发，
        // 且事件里冻结的就是**发起时的**那个创建时刻（不是后来 map 里的新值）。
        let mut same_gen_prev = session("same", SessionStatus::Idle, "p");
        same_gen_prev.agent_type = SessionAgentType::OpenCode;
        let mut same_gen_curr = session("same", SessionStatus::Waiting, "p");
        same_gen_curr.agent_type = SessionAgentType::OpenCode;
        let same_gen = diff_transitions(
            &[same_gen_prev],
            &[same_gen_curr],
            43,
            &creations,
            &creations,
            1,
        );
        assert_eq!(same_gen.len(), 1, "同代跃迁必须照常下发：{same_gen:?}");
        assert_eq!(
            same_gen[0].window_creation,
            Some(133700000000000000),
            "同代事件必须保存发起时的原创建身份"
        );
        assert_eq!(
            same_gen[0].window_creation, events[0].window_creation,
            "两次同代跃迁必须携带同一个身份"
        );

        // **跨代不发跃迁**：上一轮读到 A、本轮读到 B 时，这不是同一行的状态变化。
        // 这里只断言「零跃迁」，不索引返回数组（空集时索引会 panic 并掩盖真实语义）。
        let mut late_prev = session("same", SessionStatus::Idle, "p");
        late_prev.agent_type = SessionAgentType::OpenCode;
        let mut late_curr = session("same", SessionStatus::Waiting, "p");
        late_curr.agent_type = SessionAgentType::OpenCode;
        let crossed = diff_transitions(
            &[late_prev],
            &[late_curr],
            43,
            &creations,
            &HashMap::from([(1u32, 133700000000000001u64)]),
            1,
        );
        assert!(
            crossed.is_empty(),
            "跨代（创建时刻不同）不得下发状态跃迁：{crossed:?}"
        );

        // **pid 复用**：前后两次扫描看到同一会话同一 pid，但冻结的创建时刻不同
        // ⇒ 这是新进程的新行，不是旧行的状态跃迁。不得下发伪跃迁（否则旧代际的
        // 最后状态会被糊到新卡上）。
        let mut reuse_prev = session("reused", SessionStatus::Idle, "p");
        reuse_prev.agent_type = SessionAgentType::OpenCode;
        let mut reuse_curr = session("reused", SessionStatus::Waiting, "p");
        reuse_curr.agent_type = SessionAgentType::OpenCode;
        let reused = diff_transitions(
            &[reuse_prev],
            &[reuse_curr],
            44,
            &HashMap::from([(1u32, 133700000000000000u64)]),
            &HashMap::from([(1u32, 133700000000000009u64)]),
            1,
        );
        assert!(
            reused.is_empty(),
            "pid 复用（创建时刻不同）不得下发状态跃迁：{reused:?}"
        );

        // 同一创建时刻的相同前后快照照常下发（对照组，证明上面的空不是被全拦）。
        let same_gen = diff_transitions(
            &[{
                let mut p = session("reused", SessionStatus::Idle, "p");
                p.agent_type = SessionAgentType::OpenCode;
                p
            }],
            &[{
                let mut c = session("reused", SessionStatus::Waiting, "p");
                c.agent_type = SessionAgentType::OpenCode;
                c
            }],
            45,
            &HashMap::from([(1u32, 133700000000000009u64)]),
            &HashMap::from([(1u32, 133700000000000009u64)]),
            1,
        );
        assert_eq!(same_gen.len(), 1, "同一代际跃迁必须照常下发");
    }

    /// D24 闸门判据（review 修复轮次 4）：`diff_transitions` 在 **diff 时**把调用方
    /// 给的扫描启动纪元原样打进事件——不得由广播路径补打（旧快照被挂起后广播也仍是
    /// 旧纪元）；`ts` 仅作 UI 时钟字段。
    #[test]
    fn diff_stamps_callers_scan_epoch() {
        let prev = session("s", SessionStatus::Idle, "p");
        let curr = session("s", SessionStatus::Processing, "p");
        let events = diff_transitions(&[prev], &[curr], 7, &HashMap::new(), &HashMap::new(), 2);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].ts, 7, "ts 仅作 UI 时钟字段");
        assert_eq!(
            events[0].scan_epoch, 2,
            "事件必须携带产生它的扫描启动纪元（diff 时传入）"
        );

        // 同一 prev/curr 用新纪元身份再做 diff：纪元号跟随调用方，不是广播时刻
        let prev = session("s", SessionStatus::Waiting, "p");
        let curr = session("s", SessionStatus::Processing, "p");
        let events = diff_transitions(&[prev], &[curr], 8, &HashMap::new(), &HashMap::new(), 5);
        assert_eq!(events[0].scan_epoch, 5, "scan_epoch 由调用方显式传入");
    }

    #[test]
    fn r02_watcher_relay_observation_must_match_snapshot() {
        let prev = session("relay-source", SessionStatus::Processing, "p");
        let curr = session("relay-source", SessionStatus::Idle, "p");
        let matching = crate::adapter::scan_bus::RelayObservation {
            session_id: curr.id.clone(),
            agent_type: "claude".into(),
            channel: "fixture-cli".into(),
            turn_id: "turn-B".into(),
            origin_action_id: Some("dispatch-B".into()),
            status: curr.status.clone(),
            termination: curr.turn_termination,
            input_writable: Some(true),
        };
        let events = diff_transitions_with_relay(
            std::slice::from_ref(&prev),
            std::slice::from_ref(&curr),
            1,
            &HashMap::new(),
            &HashMap::new(),
            2,
            std::slice::from_ref(&matching),
        );
        assert_eq!(events.len(), 1, "同源一致的观察可作为唤醒线索");

        let mut conflicting = matching;
        conflicting.termination = crate::session::TurnTermination::Completed;
        assert!(
            diff_transitions_with_relay(
                &[prev],
                &[curr],
                1,
                &HashMap::new(),
                &HashMap::new(),
                2,
                &[conflicting]
            )
            .is_empty(),
            "观察与卡片终态矛盾时不得制造归属事件"
        );
    }

    /// 全局通道单例：event_sender 每次返回同一通道——RemoteState.watcher_tx（订阅端）与
    /// 扫描循环（生产端）必须指向同一通道，否则 SSE 永远收不到事件（静默断链）。
    /// 零污染：只建一个空通道，不 spawn、不触 DB/文件系统
    #[test]
    fn event_sender_is_singleton_channel() {
        let a = event_sender();
        let b = event_sender();
        assert!(
            a.same_channel(&b),
            "event_sender 必须返回全进程唯一通道（Task 6 的 SSE 订阅依赖此不变量）"
        );
    }

    /// **R03-4（Major A）：事件 pid 与扫描纪元必须来自同一份快照。**
    ///
    /// `diff_transitions` 的 `curr` 就是那一份快照的数据；`source_pid` 取自同一个
    /// `Session`，不能是另一份快照的 pid（宿主改绑时那会让旧事件借新 pid 推进屏障）。
    #[test]
    fn diff_stamps_source_pid_from_same_snapshot() {
        let mut prev = session("s", SessionStatus::Idle, "p");
        prev.pid = 991;
        let mut curr = session("s", SessionStatus::Processing, "p");
        curr.pid = 1234;
        let events = diff_transitions(&[prev], &[curr], 7, &HashMap::new(), &HashMap::new(), 5);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].source_pid, 1234,
            "source_pid 必须取 curr（同一份快照）里该会话的 pid"
        );
        // 同一时刻的 pid=0（会话在册但无存活进程）原样透传 → 消费侧据此不推进
        let mut curr0 = session("s", SessionStatus::Processing, "p");
        curr0.pid = 0;
        let events = diff_transitions(
            &[session("s", SessionStatus::Idle, "p")],
            &[curr0],
            7,
            &HashMap::new(),
            &HashMap::new(),
            5,
        );
        assert_eq!(
            events[0].source_pid, 0,
            "无 pid 会话必须如实打 0（不得补猜）"
        );
    }

    /// wire 兼容：旧事件（无 `sourcePid` 键）反序列化后为 0，而不是报错。
    #[test]
    fn transition_event_source_pid_defaults_to_zero_on_legacy_wire() {
        let legacy = r#"{"sessionId":"s1","agentType":"claude","from":"idle","to":"processing","projectName":"p","lastMessage":null,"flapFromSubagentActivity":false,"ts":1,"scanEpoch":9}"#;
        let ev: TransitionEvent = serde_json::from_str(legacy).expect("旧 wire 必须可解析");
        assert_eq!(ev.scan_epoch, 9);
        assert_eq!(ev.source_pid, 0, "缺失 sourcePid → 0（无身份，不推进屏障）");
    }

    /// 幂等启动内核（评审 Minor ③ 自愈版）：循环存活期间重复 start 必须复用既有任务、
    /// 不重复 spawn（重复 spawn 会让同一跃迁广播多份）；任务已结束时视为不存在、允许重建。
    /// 零污染：槽都是局部变量、spawn 是计数闭包，不触全局 EVENT_TX/LOOP_HANDLE、不扫真实会话
    #[test]
    fn start_with_spawns_once_reuses_and_self_heals() {
        let tx_slot: OnceLock<broadcast::Sender<TransitionEvent>> = OnceLock::new();
        let handle_slot: Mutex<Option<tauri::async_runtime::JoinHandle<()>>> = Mutex::new(None);
        let spawns = Arc::new(AtomicUsize::new(0));
        // 假 spawn：spawn 一个 pending 任务（代表存活循环），并计数
        let fake_spawn = |spawns: &Arc<AtomicUsize>| {
            let spawns = spawns.clone();
            move |_tx: broadcast::Sender<TransitionEvent>| {
                spawns.fetch_add(1, Ordering::SeqCst);
                tauri::async_runtime::spawn(std::future::pending::<()>())
            }
        };
        let (s1, s2) = {
            let mut h = handle_slot.lock().unwrap();
            let s1 = start_with(&tx_slot, &mut h, fake_spawn(&spawns));
            // (1) 运行中：幂等复用，不重复 spawn
            let s2 = start_with(&tx_slot, &mut h, fake_spawn(&spawns));
            (s1, s2)
        };
        assert_eq!(
            spawns.load(Ordering::SeqCst),
            1,
            "第二次 start 必须复用存活循环，不得重复 spawn"
        );
        assert!(
            loop_handle_is_live(&handle_slot.lock().unwrap()),
            "运行中句柄应判活（is_finished=false）"
        );
        // 同一通道证明：s1 发出、s2 订阅可收
        let mut rx = s2.subscribe();
        s1.send(ev("x")).unwrap();
        assert_eq!(rx.try_recv().unwrap().session_id, "x");

        // (2) 自愈：abort 循环（模拟任务终止：panic 结束 / runtime 停机）→ 视为死，可重建
        handle_slot.lock().unwrap().as_ref().unwrap().abort();
        let mut waited = 0u32;
        while !handle_slot
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .inner()
            .is_finished()
        {
            assert!(waited < 5000, "abort 后 5s 内任务未结束，测试环境异常");
            std::thread::sleep(std::time::Duration::from_millis(1));
            waited += 1;
        }
        let s3 = {
            let mut h = handle_slot.lock().unwrap();
            start_with(&tx_slot, &mut h, fake_spawn(&spawns))
        };
        assert_eq!(
            spawns.load(Ordering::SeqCst),
            2,
            "循环已结束必须允许重建（Once 中毒场景下 watcher 再也起不来的自愈）"
        );
        assert!(
            s1.same_channel(&s3),
            "重建后仍须复用同一通道（RemoteState 订阅端不断链）"
        );
        handle_slot.lock().unwrap().as_ref().unwrap().abort(); // 清理 pending 任务
    }

    #[test]
    fn agy_p2_unknown_transition_does_not_claim_resume_or_drop_following_review() {
        let waiting = session("s", SessionStatus::Waiting, "p");
        let mut unknown = session("s", SessionStatus::Processing, "p");
        unknown.status_uncertain = Some(true);
        let edges = |a: Session, b: Session| {
            diff_transitions(&[a], &[b], 10, &HashMap::new(), &HashMap::new(), 1)
        };
        assert!(edges(waiting.clone(), unknown.clone()).is_empty());
        assert_eq!(edges(unknown, waiting).len(), 1);
    }

    #[test]
    fn agy_p2_confirmed_edges_replace_reason_and_pending_identity() {
        let mut first = session("agy", SessionStatus::Waiting, "project");
        first.agent_type = AgentType::Antigravity;
        first.status_reason = Some("tool_confirmation_pending".into());
        first.pending_object_id = Some("A".into());
        let mut next = first.clone();
        next.status_reason = Some("subagent_question_pending".into());
        next.pending_object_id = Some("B".into());
        let edge = |a: &Session, b: &Session| {
            diff_transitions(
                std::slice::from_ref(a),
                std::slice::from_ref(b),
                10,
                &HashMap::new(),
                &HashMap::new(),
                1,
            )
        };
        let wire = serde_json::to_value(&edge(&first, &next)[0]).unwrap();
        assert_eq!(wire["statusReason"], "subagent_question_pending");
        assert_eq!(wire["pendingObjectId"], "B");
        let mut grey = next.clone();
        grey.status_uncertain = Some(true);
        assert!(edge(&next, &grey).is_empty());
        assert_eq!(edge(&grey, &next).len(), 1);
        assert!(edge(&next, &next).is_empty());
        next.status_reason = Some("stop_error".into());
        next.pending_object_id = None;
        assert_eq!(edge(&first, &next)[0].pending_object_id, None);
    }

    #[test]
    fn diff_suppresses_uncertain_idle_and_finished_transitions() {
        let prev = session("s-uncertain", SessionStatus::Processing, "p");
        let mut curr_idle = session("s-uncertain", SessionStatus::Idle, "p");
        curr_idle.status_uncertain = Some(true);
        let events = diff_transitions(
            &[prev.clone()],
            &[curr_idle],
            10,
            &HashMap::new(),
            &HashMap::new(),
            1,
        );
        assert!(
            events.is_empty(),
            "status_uncertain=Some(true) 转 Idle 不得发完成 TransitionEvent"
        );

        let mut curr_finished = session("s-uncertain", SessionStatus::Finished, "p");
        curr_finished.status_uncertain = Some(true);
        let events = diff_transitions(
            &[prev.clone()],
            &[curr_finished],
            11,
            &HashMap::new(),
            &HashMap::new(),
            2,
        );
        assert!(
            events.is_empty(),
            "status_uncertain=Some(true) 转 Finished 不得发完成 TransitionEvent"
        );

        // 对照：确定态转 Idle 仍正常发事件
        let curr_certain = session("s-uncertain", SessionStatus::Idle, "p");
        let events = diff_transitions(
            &[prev],
            &[curr_certain],
            12,
            &HashMap::new(),
            &HashMap::new(),
            3,
        );
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn diff_emits_waiting_transition_when_pending_object_id_changes() {
        let mut prev = session("s-wait", SessionStatus::Waiting, "p");
        prev.pending_object_id = Some("obj-1".into());
        let mut curr_same = session("s-wait", SessionStatus::Waiting, "p");
        curr_same.pending_object_id = Some("obj-1".into());
        assert!(
            diff_transitions(
                &[prev.clone()],
                &[curr_same],
                1,
                &HashMap::new(),
                &HashMap::new(),
                1,
            )
            .is_empty(),
            "同一 pending_object_id 不重复发射"
        );

        let mut curr_new = session("s-wait", SessionStatus::Waiting, "p");
        curr_new.pending_object_id = Some("obj-2".into());
        let events = diff_transitions(
            &[prev.clone()],
            &[curr_new],
            2,
            &HashMap::new(),
            &HashMap::new(),
            2,
        );
        assert_eq!(events.len(), 1, "Waiting 下新审批对象必须发射提醒事件");
        assert_eq!(events[0].from, "waiting");
        assert_eq!(events[0].to, "waiting");

        let mut curr_none = session("s-wait", SessionStatus::Waiting, "p");
        curr_none.pending_object_id = None;
        assert!(
            diff_transitions(
                &[prev],
                &[curr_none],
                3,
                &HashMap::new(),
                &HashMap::new(),
                3
            )
            .is_empty(),
            "pending_object_id 变为 None 不发射新审批对象事件"
        );
    }

    /// 源码锁（Task 5）：watcher 只消费扫描总线快照，不得再自行扫描——否则进程内
    /// 出现第二个轮询扫描者，违反「扫描总线是唯一扫描者」契约。注释里提及历史可以，
    /// 可执行调用一律禁止。`concat!` 拆开字面量：include_str! 会把本测试自身读进
    /// `src`，整串字面量会自我命中（永久红）
    #[test]
    fn watcher_source_does_not_call_get_all_sessions() {
        let src = include_str!("watcher.rs");
        assert!(
            !src.contains(concat!("crate::adapter::", "get_all_sessions,")),
            "watcher 不得再调用会话扫描（扫描已归 adapter::scan_bus）"
        );
        assert!(
            !src.contains(concat!("crate::adapter::", "get_all_sessions()")),
            "watcher 不得再调用会话扫描（扫描已归 adapter::scan_bus）"
        );
    }
}
