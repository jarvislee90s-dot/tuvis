// Codex 动作账本 DAO（Codex Desktop IPC Task 7）：远程控制动作的原子登记/派发/结果、
// 普通消息持久 FIFO 与重启恢复。
//
// 状态机（state 列，snake_case 存储；S2 起 NotSent 一律终态——没有
// reserved+headless_compat 中间态，兜底 handoff 已随 Desktop 自动 headless 废除）：
//
//   register ──→ queued ──(reserve, CAS)──→ reserved ──(finish)──→ accepted / rejected / unknown
//                  │
//                  │(retract, CAS)                (finish_queued_refusal, CAS：S2 入队前拒绝
//                  ▼                              —— 设备吊销 / native_pending / queue_paused，
//              cancelled                          写尝试未开始)
//                                             queued ──→ rejected
//
// 硬约束（计划 Task 7 逐句 + S2 裁决）：
// * FIFO 按 seq（AUTOINCREMENT）排序，不按毫秒/随机 UUID；
// * reserve = CAS queued→reserved，且与审计起始行**同事务**（DB 失败零投递）；
// * 入队前拒绝 = queued→rejected 的 CAS（`finish_queued_refusal`）：动作不留 queued
//   （否则会被当作可派发工作重复闸队列）、不虚 reserved（写尝试从未开始）；
// * finish：NotSent（明确零投递）在同一事务清 compat fence（这类动作没有 Turn，不等待
//   Turn 结束）；Accepted/Unknown 不动 fence——clear 需终态 + 只读核对证据（Task 8 接线）；
//   compat_outstanding 槽位现只承载 Turn 顺序绑定（R6.3）与既有遗留 fence，无兜底写入点；
// * 撤回 = CAS queued→cancelled，保留 actionId 墓碑、清正文并审计；reserved/accepted/
//   unknown 不可撤；
// * 审批答案只存 payload_hash，queued_text 只存普通消息**原文**（来源标记派发时组装）。
//
// 本层全部为 `*_conn(&Connection, …)` 形态（与 sibling DAO 一致）；调用方
// `services::codex_control::ActionStore` 在 DeviceStore 锁内调用，绝不跨 await 持锁。
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::services::codex_desktop_ipc::async_question::AsyncAnswerRoute;
use crate::services::codex_desktop_ipc::capability::{ObservedTarget, CONTRACT_RULE_VERSION};
use crate::services::codex_desktop_ipc::types::{
    ActionReceipt, ActionState, ControlRoute, Delivery, ThreadKey,
};

/// SELECT 列清单（顺序与 [`row_action`] 对齐）
const COLS: &str = "seq, action_id, device_id, device_name, thread_id, kind, request_key, \
     context_token, payload_hash, client_message_id, state, route, queued_text, created_at, \
     updated_at, receipt_json, compat_outstanding, compat_message_id, compat_turn_id, \
     compat_rollout_path, compat_rollout_baseline, compat_wire_hash, barrier_force_released_at, \
     signature_applied, async_answer_route, frozen_text, frozen_signature_applied, \
     zero_write_at, zero_write_reason";
/// 只允许开回合路径建立顺序屏障；未知新词也不能按旧 idle 放行。
const TURN_FENCE_ELIGIBLE: &str = "(kind <> 'async_question' OR async_answer_route IS NULL \
     OR async_answer_route = 'idle_start')";
// =====================================================
// 枚举 ⇄ 存储串（serde snake_case 同形；手工映射保证坏值显式报错不静默）
// =====================================================
pub(crate) fn state_to_str(s: ActionState) -> &'static str {
    match s {
        ActionState::Queued => "queued",
        ActionState::Reserved => "reserved",
        ActionState::Accepted => "accepted",
        ActionState::Rejected => "rejected",
        ActionState::Unknown => "unknown",
        ActionState::Cancelled => "cancelled",
    }
}

fn state_from_str(s: &str) -> Option<ActionState> {
    match s {
        "queued" => Some(ActionState::Queued),
        "reserved" => Some(ActionState::Reserved),
        "accepted" => Some(ActionState::Accepted),
        "rejected" => Some(ActionState::Rejected),
        "unknown" => Some(ActionState::Unknown),
        "cancelled" => Some(ActionState::Cancelled),
        _ => None,
    }
}

pub(crate) fn route_to_str(r: ControlRoute) -> &'static str {
    match r {
        ControlRoute::DesktopIpc => "desktop_ipc",
        ControlRoute::HeadlessCompat => "headless_compat",
        // 独立取值：AX 动作不得在库里冒充 IPC，否则按 route 判 IPC 的去重、
        // 屏障与完成证据逻辑会误以为拿到了 App 回执。
        ControlRoute::DesktopAx => "desktop_ax",
        // Windows UIA 独立取值：不得在库里冒充 AX（两类身份证据不可互换）。
        ControlRoute::DesktopUia => "desktop_uia",
        // Windows 官方 App 原生队列独立取值：与 IPC/UIA/AX 证据面均不可互换。
        ControlRoute::DesktopNativeQueue => "desktop_native_queue",
        ControlRoute::None => "none",
    }
}

fn route_from_str(s: &str) -> Option<ControlRoute> {
    match s {
        "desktop_ipc" => Some(ControlRoute::DesktopIpc),
        "headless_compat" => Some(ControlRoute::HeadlessCompat),
        "desktop_ax" => Some(ControlRoute::DesktopAx),
        "desktop_uia" => Some(ControlRoute::DesktopUia),
        "desktop_native_queue" => Some(ControlRoute::DesktopNativeQueue),
        "none" => Some(ControlRoute::None),
        _ => None,
    }
}

fn delivery_to_state(d: Delivery) -> ActionState {
    match d {
        // NotSent = 明确零投递 → 落 rejected（回执 JSON 保留 NotSent 语义供区分）
        Delivery::NotSent | Delivery::Rejected => ActionState::Rejected,
        Delivery::Accepted => ActionState::Accepted,
        Delivery::UnknownDelivery => ActionState::Unknown,
    }
}

// =====================================================
// 行结构与 PR #117 兼容 fence
// =====================================================
/// 账本整行（内部读取类型；不发给浏览器——对外只出 [`CodexActionView`]）
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ActionRow {
    pub seq: i64,
    pub action_id: String,
    pub device_id: String,
    pub device_name: String,
    pub thread_id: String,
    pub kind: String,
    pub request_key: Option<String>,
    pub context_token: Option<String>,
    pub payload_hash: String,
    pub client_message_id: String,
    pub state: ActionState,
    pub route: ControlRoute,
    pub queued_text: Option<String>,
    pub receipt: Option<ActionReceipt>,
    pub compat_outstanding: bool,
    pub compat_message_id: Option<String>,
    pub compat_turn_id: Option<String>,
    pub compat_rollout_path: Option<String>,
    pub compat_rollout_baseline: Option<u64>,
    pub compat_wire_hash: Option<String>,
    /// 人工解除屏障的时间戳（2026-10-19 无出口屏障修复）：非 NULL = 该行屏障已被
    /// 人工解除——所有置 `compat_outstanding=1` 的写点带同名单调性守卫，解除后
    /// 任何路径不得把屏障置回（老库经迁移补列，存量行全 NULL = 从未人工解除）。
    pub barrier_force_released_at: Option<i64>,
    /// 签名开关冻结值：Some(true)=正文已带签名，Some(false)=裸正文，
    /// None=本列上线前的旧行（按升级前语义恒带签名派发）。
    pub signature_applied: Option<bool>,
    /// 显式运行中答案不产生新回合；旧 NULL 保留 legacy idle 语义。
    pub async_answer_route: Option<AsyncAnswerRoute>,
    /// C03：reserve 时冻结的最终 wire 文本（`queued_text` 派发时清零后仍可恢复）。
    /// None = 升级前 reserve 的行（无冻结副本；重启恢复不得据此自动回队）。
    pub frozen_text: Option<String>,
    /// C03：reserve 时冻结的签名事实（与 frozen_text 成对写入）。
    pub frozen_signature_applied: Option<bool>,
    /// C03：持久零写证据（writer 证实首字节前退出）。只有非 NULL 才允许重启后
    /// 自动恢复待发；缺冻结原文时保守转 unknown。
    pub zero_write_at: Option<i64>,
    pub zero_write_reason: Option<String>,
}

impl ActionRow {
    pub(crate) fn is_active_async_answer(&self) -> bool {
        self.kind == "async_question"
            && self.async_answer_route == Some(AsyncAnswerRoute::ActiveSteer)
    }
}

/// PR #117 兼容兜底 fence（服务端内部类型，计划 Task 7 明文）：桥接前记录 rollout
/// 基线与已组装文本 hash；跨热重启与应用重启持久保存，A 恢复不得绕过。
#[derive(Debug, Clone, PartialEq)]
pub struct CompatFence {
    pub action_id: String,
    pub queued_message_id: Option<String>,
    pub turn_id: Option<String>,
    pub rollout_path: Option<String>,
    pub rollout_baseline: Option<u64>,
    pub wire_hash: Option<String>,
}

fn row_action(row: &rusqlite::Row) -> rusqlite::Result<ActionRow> {
    let state: String = row.get(10)?;
    let route: String = row.get(11)?;
    let receipt_json: Option<String> = row.get(15)?;
    let async_answer_route: Option<String> = row.get(24)?;
    let async_answer_route = async_answer_route
        .map(|word| {
            AsyncAnswerRoute::parse(&word).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    24,
                    rusqlite::types::Type::Text,
                    format!("unknown codex_actions.async_answer_route: {word}").into(),
                )
            })
        })
        .transpose()?;
    Ok(ActionRow {
        seq: row.get(0)?,
        action_id: row.get(1)?,
        device_id: row.get(2)?,
        device_name: row.get(3)?,
        thread_id: row.get(4)?,
        kind: row.get(5)?,
        request_key: row.get(6)?,
        context_token: row.get(7)?,
        payload_hash: row.get(8)?,
        client_message_id: row.get(9)?,
        state: state_from_str(&state).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                10,
                rusqlite::types::Type::Text,
                format!("unknown codex_actions.state: {state}").into(),
            )
        })?,
        route: route_from_str(&route).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                11,
                rusqlite::types::Type::Text,
                format!("unknown codex_actions.route: {route}").into(),
            )
        })?,
        queued_text: row.get(12)?,
        receipt: receipt_json.and_then(|j| serde_json::from_str(&j).ok()),
        compat_outstanding: row.get::<_, i64>(16)? != 0,
        compat_message_id: row.get(17)?,
        compat_turn_id: row.get(18)?,
        compat_rollout_path: row.get(19)?,
        // rusqlite 0.40 无 u64 FromSql/ToSql：经 i64 存取（基线是文件字节数，恒 ≥ 0）
        compat_rollout_baseline: row.get::<_, Option<i64>>(20)?.map(|v| v.max(0) as u64),
        compat_wire_hash: row.get(21)?,
        barrier_force_released_at: row.get(22)?,
        signature_applied: row.get::<_, Option<i64>>(23)?.map(|v| v != 0),
        async_answer_route,
        frozen_text: row.get(25)?,
        frozen_signature_applied: row.get::<_, Option<i64>>(26)?.map(|v| v != 0),
        zero_write_at: row.get(27)?,
        zero_write_reason: row.get(28)?,
    })
}

pub(crate) fn get_row(conn: &Connection, action_id: &str) -> rusqlite::Result<Option<ActionRow>> {
    let sql = format!("SELECT {COLS} FROM codex_actions WHERE action_id = ?1");
    conn.query_row(&sql, [action_id], row_action).optional()
}

// =====================================================
// 登记 / 查询
// =====================================================
/// 登记新动作（UNIQUE(action_id) 冲突由调用方 [`get_row`] 复查做幂等/冲突判定）
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_action_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    device_name: &str,
    thread_id: &str,
    kind: &str,
    request_key: Option<&str>,
    context_token: Option<&str>,
    payload_hash: &str,
    raw_text: Option<&str>,
    client_message_id: &str,
    now_ms: i64,
) -> rusqlite::Result<ActionRow> {
    insert_action_conn_signed(
        conn,
        action_id,
        device_id,
        device_name,
        thread_id,
        kind,
        request_key,
        context_token,
        payload_hash,
        raw_text,
        None,
        client_message_id,
        now_ms,
    )
}

/// 带签名冻结值的登记变体（生产 queue register 使用；旧 12 参入口保留给既有测试）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_action_conn_signed(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    device_name: &str,
    thread_id: &str,
    kind: &str,
    request_key: Option<&str>,
    context_token: Option<&str>,
    payload_hash: &str,
    raw_text: Option<&str>,
    signature_applied: Option<bool>,
    client_message_id: &str,
    now_ms: i64,
) -> rusqlite::Result<ActionRow> {
    conn.execute(
        "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
 request_key, context_token, payload_hash, client_message_id, state, route, \
 queued_text, signature_applied, created_at, updated_at) \
 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'queued', 'none', ?10, ?11, ?12, ?12)",
        params![
            action_id,
            device_id,
            device_name,
            thread_id,
            kind,
            request_key,
            context_token,
            payload_hash,
            client_message_id,
            raw_text,
            signature_applied.map(|b| b as i64),
            now_ms
        ],
    )?;
    get_row(conn, action_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

/// 某会话 FIFO 可派队首（**按 seq 不按时间戳**）；较早的 reserved 行阻止越队。
/// R6.1（2026-10-17 审计）：普通消息 FIFO **只收 `kind='send'`**——审批/回答在
/// register→reserve 之间（或审计 INSERT 失败回滚后）残留 queued 的交互行不得被
/// 调度器当普通消息取走（交互有自己的失败/提交生命周期）。
pub(crate) fn next_queued_conn(
    conn: &Connection,
    thread_id: &str,
    block_reserved: bool,
) -> rusqlite::Result<Option<ActionRow>> {
    let sql = format!(
        "SELECT {COLS} FROM codex_actions WHERE thread_id = ?1 \
 AND (state = 'queued' OR (?2 AND state = 'reserved')) AND kind = 'send' \
 AND route != 'desktop_native_queue' \
 ORDER BY seq ASC LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![thread_id, block_reserved], row_action)
        .optional()?
        .filter(|row| row.state == ActionState::Queued))
}

/// 某会话全部 queued **普通消息**（seq 升序；position 计算与 list_queued 共用本函数；
/// R6.1 同 `next_queued_conn` 只收 `kind='send'`，队列位置视图与调度器同源）。
pub(crate) fn queued_for_thread_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<ActionRow>> {
    let sql = format!(
        "SELECT {COLS} FROM codex_actions WHERE thread_id = ?1 AND state = 'queued' \
 AND kind = 'send' \
 ORDER BY seq ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([thread_id], row_action)?;
    rows.collect()
}

/// 一次超龄 reserved 清扫的结果。C03（同一 Hub 运行期恢复）把「零写恢复事务
/// 已提交」与「普通 unknown 收敛」分成两条事实：只有前者可作为解除内存旧占位的
/// 持久事务证据；单纯在账本里看到 `queued` 不构成解除依据。
#[derive(Debug, Default)]
pub struct StaleReservedSweep {
    /// 凭持久零写证据完成原位恢复（reserved→queued，seq 不变，事务已提交）的
    /// `(action_id, thread_id)`。
    pub(crate) restored: Vec<(String, String)>,
    /// 收敛为 unknown 的 `(action_id, thread_id)`。恢复失败仍保持 reserved 的行
    /// 不在任何列表（下一轮重试）。
    pub(crate) converged_unknown: Vec<(String, String)>,
}

impl StaleReservedSweep {
    /// 本轮命中动作全集（调度器枚举待发 thread 用）。
    pub(crate) fn action_rows(&self) -> impl Iterator<Item = &(String, String)> {
        self.restored.iter().chain(self.converged_unknown.iter())
    }
}

/// 启动恢复：reserved → unknown（writer 已接手但进程消失 = 投递结果未知；绝不回
/// queued）。queued 行不受影响，仍按序可发。返回恢复条数。
/// R9 复审 P2-2：运行期收敛——派发等待者被取消后，reserved 行可能永远停留在
/// 账本上（落账路径已随 future 丢弃）。与启动 `recover_reserved` 同语义（reserved
/// → unknown，不回 queued）：仅收敛 route=desktop_ipc、无 compat 屏障、超龄（远超
/// RPC 15s 超时）的行；同事务写审计（result=unknown，诚实不虚称完成）。
pub(crate) fn mark_stale_reserved_unknown_conn(
    conn: &Connection,
    max_age_ms: i64,
    now_ms: i64,
) -> rusqlite::Result<StaleReservedSweep> {
    let cutoff = now_ms - max_age_ms;
    let mut stmt = conn.prepare(
        "SELECT seq, action_id, thread_id FROM codex_actions
 WHERE state = 'reserved' AND route = 'desktop_ipc'
 AND kind IN ('send', 'async_question')
 AND (compat_outstanding IS NULL OR compat_outstanding = 0)
 AND barrier_force_released_at IS NULL
 AND updated_at <= ?1
 AND NOT EXISTS (SELECT 1 FROM codex_send_batch_members m WHERE m.member_id=codex_actions.action_id AND m.leader_id<>m.member_id)",
    )?;
    let rows: Vec<(i64, String, String)> = stmt
        .query_map([cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut sweep = StaleReservedSweep::default();
    for (seq, action_id, thread_id) in rows {
        // C03：持久零写证据在册 → 先凭证据恢复原待发项（seq 不变）。恢复失败
        // （DB 故障等）时**保持 reserved 冻结**等下一轮，绝不把「有零写证据但
        // 暂未恢复成功」的行收敛成 unknown（unknown 屏障会永久阻止自动恢复）。
        // 仅成功的持久恢复事务释放冻结载荷，也只有它进入 `restored`（同一 Hub
        // 的运行期闭环只能凭这条已提交事务解除旧占位）。
        match get_row(conn, &action_id)? {
            Some(row) if row.zero_write_at.is_some() && row.frozen_text.is_some() => {
                match restore_zero_write_conn(conn, &action_id, now_ms) {
                    Ok(true) => {
                        sweep.restored.push((action_id, thread_id));
                        continue;
                    }
                    Ok(false) => continue, // 证据在册但恢复未成：保守保持 reserved
                    Err(e) => {
                        log::error!(
                            "codex_actions: 零写恢复失败（保持 reserved）action={action_id} err={e}"
                        );
                        continue;
                    }
                }
            }
            _ => {}
        }
        let tx = conn.unchecked_transaction()?;
        // 2026-10-17 复审 P3-3：desktop_ipc 普通消息的 unknown 收敛同时存**保守
        // 屏障**（compat_outstanding=1、无 turn 身份）——Original Turn 可能已收到
        //（ack/落账丢失），重启后顺序限制同样保守在册（无身份不自动释放；与
        // finish_with_turn_barrier 的 Unknown 口径一致）。kind='send' 限定普通
        // 消息（审批行无 Turn 顺序语义）。
        // Task2 单调守卫：verified 核销在册的源动作收敛状态但**不**重置屏障
        //（CASE 保持原列值——核销事实已消化屏障，收尾事实照常落账）。
        tx.execute(
            &format!(
                "UPDATE codex_actions SET state='unknown', queued_text=NULL, updated_at=?2,
 receipt_json=?3,
 compat_outstanding = CASE WHEN {eligible} AND NOT {p} THEN 1 ELSE compat_outstanding END,
 compat_turn_id = CASE WHEN {eligible} AND NOT {p} THEN NULL ELSE compat_turn_id END
 WHERE seq=?1 AND state='reserved'",
                eligible = TURN_FENCE_ELIGIBLE,
                p = VERIFIED_RESOLVED_PREDICATE
            ),
            rusqlite::params![
                seq,
                now_ms,
                serde_json::json!({
                    "actionId": action_id,
                    "delivery": "unknown_delivery",
                    "route": "desktop_ipc",
                    "reasonCode": "aborted_dispatch_unknown"
                })
                .to_string()
            ],
        )?;
        crate::database::dao::write_audit::record_conn_checked(
            &tx,
            now_ms,
            "system",
            "system",
            "codex",
            thread_id.as_str(),
            "codex_desktop_ipc",
            "codex_send",
            &format!("{{\"actionId\":\"{action_id}\"}}"),
            "unknown:aborted_dispatch_unknown",
        )?;
        // 复审 round 4（V2）：reserved → unknown 收尾，同事务演进 claim（清除）
        clear_write_claim_conn(&tx, &action_id)?;
        tx.commit()?;
        sweep.converged_unknown.push((action_id, thread_id));
    }
    Ok(sweep)
}

pub(crate) fn recover_reserved_conn(conn: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    // 原生队列先行收敛（契约 §2.1/§5.3）：`about_to_spawn` 可能已越过提交点，
    // 必须落 `unknown`（`nq_interrupted_in_flight`）且**严禁重新 spawn**；同一
    // 事务把 `codex_native_queue_actions.phase` 与 `codex_actions` 状态成对推进。
    // 收敛后的行不再是 `reserved`，不会进入下方通用恢复循环。
    //
    // 门控：`codex_native_queue` DAO 与原生队列家族同门控（普通 Windows
    // debug/release、非 Windows 未编入）。未编入时该表不存在，也就没有需要
    // 先行收敛的原生队列行 —— 直接跳过，通用 reserved 恢复循环照常执行。
    #[cfg(all(
        any(windows, target_os = "macos"),
        any(
            feature = "codex-native-queue-core",
            all(
                debug_assertions,
                any(
                    feature = "native-queue-phase1-candidate",
                    feature = "native-queue-reader-tests",
                    feature = "native-queue-e2e",
                    feature = "windows-codex-dev-scope",
                    test
                )
            )
        )
    ))]
    let mut n = crate::database::dao::codex_native_queue::recover_interrupted_native_queue_conn(
        conn, now_ms,
    )?;
    #[cfg(not(all(
        any(windows, target_os = "macos"),
        any(
            feature = "codex-native-queue-core",
            all(
                debug_assertions,
                any(
                    feature = "native-queue-phase1-candidate",
                    feature = "native-queue-reader-tests",
                    feature = "native-queue-e2e",
                    feature = "windows-codex-dev-scope",
                    test
                )
            )
        )
    )))]
    let mut n = 0usize;
    let reserved: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT action_id FROM codex_actions WHERE state = 'reserved' AND NOT EXISTS (SELECT 1 FROM codex_send_batch_members m WHERE m.member_id=codex_actions.action_id AND m.leader_id<>m.member_id) ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for action_id in reserved {
        n += recover_one_conn(conn, &action_id, now_ms)?;
    }
    Ok(n)
}

/// C03：写入**持久零写证据**（writer 已证实首字节前退出）。只作用于仍 reserved 的
/// 行；不刷新 `updated_at`（龄期继续按原派发时点起算，运行期清扫可及时接管）。
/// 幂等：重复写入覆盖原因不影响语义。返回是否命中 reserved 行。
pub(crate) fn mark_zero_write_conn(
    conn: &Connection,
    action_id: &str,
    reason: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE codex_actions SET zero_write_at = ?2, zero_write_reason = ?3 \
 WHERE action_id = ?1 AND state = 'reserved'",
        params![action_id, now_ms, reason],
    )?;
    Ok(n > 0)
}

/// C03：**凭持久零写证据恢复原待发项**（reserved → queued；seq 不变 = 原 FIFO
/// 位置不变）。硬条件：`zero_write_at` 非 NULL（确证零写）且 `frozen_text` 非 NULL
/// （原文可恢复）。任一缺失 → 保守保持 reserved（调用方按既有 unknown+屏障收敛），
/// 绝不拿 UI 现存草稿补旧动作。成功后清冻结副本与零写证据（**只有成功的持久
/// 事务才释放**）、清写权 claim（允许重新派发），记 `requeued_zero_write` 审计。
/// 返回是否本次实际恢复。
pub(crate) fn restore_zero_write_conn(
    conn: &Connection,
    action_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let Some(row) = get_row(&tx, action_id)? else {
        return Ok(false);
    };
    if row.state != ActionState::Reserved
        || row.zero_write_at.is_none()
        || row.frozen_text.is_none()
    {
        return Ok(false);
    }
    // 原文与签名事实按 reserve 时的冻结值恢复（**只**用冻结副本，绝不取 UI 现存
    // 草稿或当前设置）；签名列 NULL（旧行）保持旧行语义。
    let frozen_text = row
        .frozen_text
        .clone()
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let frozen_signed = row.frozen_signature_applied;
    // 审计要记录**恢复依据**（取材于 UPDATE 前；UPDATE 会同时清零证据列）。
    let zero_reason = row.zero_write_reason.clone().unwrap_or_default();
    let n = tx.execute(
        "UPDATE codex_actions SET state = 'queued', route = 'none', \
 queued_text = ?3, signature_applied = ?4, \
 frozen_text = NULL, frozen_signature_applied = NULL, \
 zero_write_at = NULL, zero_write_reason = NULL, updated_at = ?2 \
 WHERE action_id = ?1 AND state = 'reserved' \
 AND zero_write_at IS NOT NULL AND frozen_text IS NOT NULL",
        params![
            action_id,
            now_ms,
            frozen_text,
            frozen_signed.map(|b| b as i64)
        ],
    )?;
    if n != 1 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE codex_write_revoke SET claimed_at = NULL WHERE action_id = ?1",
        [action_id],
    )?;
    let row = get_row(&tx, action_id)?.ok_or(rusqlite::Error::InvalidQuery)?;
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "codex_desktop_ipc",
        audit_action_of(&row.kind),
        &audit_summary(&row),
        &format!("requeued_zero_write:{zero_reason}"),
    )?;
    tx.commit()?;
    Ok(true)
}

/// 单条恢复：C03 起先看**持久零写证据**——`zero_write_at` 非 NULL 且冻结原文可
/// 恢复（reserved→queued，seq 不变）时凭证据恢复原待发项，**不**转 unknown；
/// 其余 reserved 按既有语义转 unknown（可能已写出，屏障保留；冻结载荷保留供
/// 人工核对，绝不自动重发）。unknown 回执带保留 route 与 reason（供界面
///「投递结果未知，请在 Desktop 核对」）。
fn recover_one_conn(conn: &Connection, action_id: &str, now_ms: i64) -> rusqlite::Result<usize> {
    let row = get_row(conn, action_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    if row.route == ControlRoute::DesktopUia {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        #[cfg(windows)]
        if read_uia_w4_purpose_conn(&tx, action_id)?.is_some() {
            return Ok(0);
        }
        let phase = tx
            .query_row(
                "SELECT phase FROM codex_uia_action_phase WHERE action_id = ?1",
                [action_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let reason = match phase.as_deref() {
            Some("registered") => Some("uia_restart_not_touched"),
            Some("navigated") => Some("uia_restart_navigation_only"),
            Some("about_to_fill" | "filled") => Some("uia_restart_editor_may_be_touched"),
            _ => None,
        };
        if let Some(reason) = reason {
            finish_conn(
                &tx,
                &ActionReceipt {
                    action_id: action_id.to_string(),
                    delivery: Delivery::NotSent,
                    route: row.route,
                    turn_id: None,
                    envelope_id: None,
                    reason_code: Some(reason.into()),
                },
                now_ms,
            )?;
            clear_write_claim_conn(&tx, action_id)?;
            tx.commit()?;
            return Ok(1);
        }
    }
    // C03：只有**持久**零写证据 + 可恢复原文才自动恢复待发。证据在册但恢复
    // 事务失败（DB 故障等）→ 保守保持 reserved（冻结载荷与证据都在，下一轮
    // 重试），绝不转 unknown（unknown 屏障会让原载荷永久退出自动接力）。
    // 证据在册但缺冻结原文 → 无法重发，按未知屏障保守收尾（不猜 UI 草稿）。
    if row.state == ActionState::Reserved
        && row.zero_write_at.is_some()
        && row.frozen_text.is_some()
    {
        match restore_zero_write_conn(conn, action_id, now_ms) {
            Ok(true) => return Ok(1),
            Ok(false) => return Ok(0),
            Err(e) => {
                log::error!(
                    "codex_actions: 零点恢复失败（保持 reserved）action={action_id} err={e}"
                );
                return Ok(0);
            }
        }
    }
    let receipt = ActionReceipt {
        action_id: action_id.to_string(),
        delivery: Delivery::UnknownDelivery,
        route: row.route,
        turn_id: None,
        envelope_id: None,
        reason_code: Some("process_restart".to_string()),
    };
    let receipt_json = serde_json::to_string(&receipt)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    // 2026-10-17 复审 P3-3：desktop_ipc 普通消息的启动恢复同样存保守屏障
    //（RPC 可能已到达 Desktop、落账前崩溃——重启后顺序限制保守在册）
    // `barrier_force_released_at IS NULL` 守卫（2026-10-19）：人工解除过的行不回置
    // 屏障（单调性；解除行必为终态，正常不可达，守卫使不变量结构化）。
    // Task2 单调守卫（第 6 写点）：verified 核销在册的源动作恢复 state/receipt
    // 照常落账（不抹旧动作事实），但两处屏障列 CASE 不重置（屏障已随核销消化，
    // 重启恢复不得 out0→1）。
    let sql = format!(
        "UPDATE codex_actions SET state = 'unknown', receipt_json = ?2, updated_at = ?3,
 compat_outstanding = CASE WHEN (route = 'desktop_ipc' AND kind IN ('send', 'async_question') AND {eligible}
 OR route IN ('desktop_ax', 'desktop_uia') AND kind = 'send'
 OR route = 'desktop_native_queue' AND kind = 'send') AND NOT {p}
 THEN 1 ELSE compat_outstanding END,
 compat_turn_id = CASE WHEN route = 'desktop_ipc'
 AND kind IN ('send', 'async_question') AND {eligible}
 AND NOT {p}
 THEN NULL ELSE compat_turn_id END
 WHERE action_id = ?1 AND state = 'reserved'
 AND barrier_force_released_at IS NULL",
        eligible = TURN_FENCE_ELIGIBLE,
        p = VERIFIED_RESOLVED_PREDICATE
    );
    let n = conn.execute(&sql, params![action_id, receipt_json, now_ms])?;
    // 复审 round 4（V2）：重启恢复 reserved → unknown 同为收尾——claim 演进（清除）
    clear_write_claim_conn(conn, action_id)?;
    Ok(n)
}

// =====================================================
// 派发状态机（CAS）
// =====================================================
/// CAS queued→reserved，**与审计起始行同事务**（reserve 被审计表拒绝时整体回滚，
/// 动作保持 queued——DB 失败零投递）。queued_text 照旧在派发时清零（队列视图
/// 语义不变），但原文与签名事实**同语句拷贝到冻结列**——此后零写回队的持久事务
/// 失败/进程退出，原载荷仍可恢复（C03）。
pub(crate) fn reserve_conn(
    conn: &Connection,
    action_id: &str,
    route: ControlRoute,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let n = tx.execute(
        "UPDATE codex_actions SET state = 'reserved', route = ?2, queued_text = NULL, \
 frozen_text = queued_text, frozen_signature_applied = signature_applied, \
 updated_at = ?3 \
 WHERE action_id = ?1 AND state = 'queued'",
        params![action_id, route_to_str(route), now_ms],
    )?;
    if n == 0 {
        return Ok(false); // CAS 失败（已撤/已派发），零审计零投递
    }
    let Some(row) = get_row(&tx, action_id)? else {
        return Ok(false);
    };
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "codex_desktop_ipc",
        audit_action_of(&row.kind),
        &audit_summary(&row),
        "reserved",
    )?;
    tx.commit()?;
    Ok(true)
}

/// **登记 + 立即冻结通道**（单事务）。
///
/// # 为什么必须是一个事务
///
/// `register` 之后若进程在 `reserve` 之前死掉，会留下 `state='queued'` 且
/// `route='none'` 的行。`queued` 在语义上等于「**零副作用、可安全重来**」——
/// 但对 AX 通道而言这是假的：调用方是"确定要发"才登记的，留下 queued 行会让
/// 重启后的清理逻辑把它当没发生，而手机端可能已经收到"处理中"。
///
/// 本函数把两步合成一次提交：要么都成（reserved + 通道已冻结），要么都不成
/// （无行）。语义上等价于「登记即进入写路径」。
#[allow(clippy::too_many_arguments)] // 参数与 insert_action_conn_signed 一一对应；少传一个就会静默用默认值
pub(crate) fn insert_reserved_conn_signed(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    device_name: &str,
    thread_id: &str,
    kind: &str,
    request_key: Option<&str>,
    context_token: Option<&str>,
    payload_hash: &str,
    raw_text: Option<&str>,
    signature_applied: Option<bool>,
    client_message_id: &str,
    route: ControlRoute,
    now_ms: i64,
) -> rusqlite::Result<Option<ActionRow>> {
    // IMMEDIATE：用途判定与登记写入必须与 `bind_uia_w4_purpose_conn` 的
    // IMMEDIATE 事务串行化。DEFERRED 事务的 SELECT 可能读到绑定前快照，
    // 随后 INSERT 把 W4 动作写成普通 Reserved。
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    #[cfg(windows)]
    if route == ControlRoute::DesktopUia && read_uia_w4_purpose_conn(&tx, action_id)?.is_some() {
        // 普通登记路径（无票的 `ActionStore::register_reserved` / UIA Journal
        // 兜底）遇到 W4 用途动作：一律拒绝登记，不产生任何账本行。
        return Ok(None);
    }
    let result = insert_reserved_in_tx(
        &tx,
        action_id,
        device_id,
        device_name,
        thread_id,
        kind,
        request_key,
        context_token,
        payload_hash,
        raw_text,
        signature_applied,
        client_message_id,
        route,
        now_ms,
    )?;
    if result.is_some() {
        tx.commit()?;
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn insert_reserved_in_tx(
    tx: &rusqlite::Transaction<'_>,
    action_id: &str,
    device_id: &str,
    device_name: &str,
    thread_id: &str,
    kind: &str,
    request_key: Option<&str>,
    context_token: Option<&str>,
    payload_hash: &str,
    raw_text: Option<&str>,
    signature_applied: Option<bool>,
    client_message_id: &str,
    route: ControlRoute,
    now_ms: i64,
) -> rusqlite::Result<Option<ActionRow>> {
    // 已存在 → 不覆盖（调用方按 Duplicate 处理）。
    if get_row(tx, action_id)?.is_some() {
        return Ok(None);
    }
    if matches!(route, ControlRoute::DesktopAx | ControlRoute::DesktopUia)
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM codex_actions WHERE thread_id = ?1 \
             AND (state = 'reserved' OR (compat_outstanding = 1 AND barrier_force_released_at IS NULL)))",
            [thread_id],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(None);
    }
    insert_action_conn_signed(
        tx,
        action_id,
        device_id,
        device_name,
        thread_id,
        kind,
        request_key,
        context_token,
        payload_hash,
        raw_text,
        signature_applied,
        client_message_id,
        now_ms,
    )?;
    let n = tx.execute(
        "UPDATE codex_actions SET state = 'reserved', route = ?2, queued_text = NULL, \
 updated_at = ?3, compat_outstanding = CASE WHEN ?2 IN ('desktop_ax', 'desktop_uia') THEN 1 ELSE compat_outstanding END \
 WHERE action_id = ?1 AND state = 'queued'",
        params![action_id, route_to_str(route), now_ms],
    )?;
    if n == 0 {
        // 刚插入却 CAS 不到，只可能是并发删/改 —— 回滚，不留半截行。
        return Ok(None);
    }
    let Some(row) = get_row(tx, action_id)? else {
        return Ok(None);
    };
    if route == ControlRoute::DesktopUia {
        tx.execute(
            "INSERT INTO codex_uia_action_phase (action_id, phase) VALUES (?1, 'registered')",
            [action_id],
        )?;
    }
    super::write_audit::record_conn_checked(
        tx,
        now_ms,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "codex_desktop_ipc",
        audit_action_of(&row.kind),
        &audit_summary(&row),
        "reserved",
    )?;
    Ok(Some(row))
}

/// 异步答题的 reserve 胜者同事务冻结路径、效果归属与起始审计；重放不能改写。
pub(crate) fn reserve_async_answer_conn(
    conn: &Connection,
    action_id: &str,
    answer_route: AsyncAnswerRoute,
    target: Option<&ObservedTarget>,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let target = target.filter(|_| answer_route.opens_turn());
    let tx = conn.unchecked_transaction()?;
    // 在覆盖冻结词前严格读取原行；未知非 NULL 词不能被本次参数静默洗成合法路径。
    if get_row(&tx, action_id)?.is_none() {
        return Ok(false);
    }
    let n = tx.execute(
        "UPDATE codex_actions SET state='reserved', route='desktop_ipc', queued_text=NULL, \
         frozen_text=queued_text, frozen_signature_applied=signature_applied, \
         async_answer_route=?2, updated_at=?3, effect_probe_key=?4, \
         effect_package_sha256=?5, effect_rule_version=?6 \
         WHERE action_id=?1 AND state='queued' AND kind='async_question' \
         AND compat_outstanding=0",
        params![
            action_id,
            answer_route.as_str(),
            now_ms,
            target.map(|target| target.probe_key.as_str()),
            target.map(|target| target.package_sha256.as_str()),
            target.map(|_| i64::from(CONTRACT_RULE_VERSION)),
        ],
    )?;
    if n == 0 {
        return Ok(false);
    }
    let row = get_row(&tx, action_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "codex_desktop_ipc",
        audit_action_of(&row.kind),
        &audit_summary(&row),
        "reserved",
    )?;
    tx.commit()?;
    Ok(true)
}

/// 写前忙回队（2026-10-20 复审 P1）：reserved → queued，恢复最终 wire 文本。
/// 只用于 adapter 在 ensure 后、**真正写出之前**判定仍忙的明确零投递；CAS 失败
/// （并发撤回/已终态）返回 false，绝不覆盖既有终态。记 `requeued_busy` 审计。
pub(crate) fn requeue_after_busy_conn(
    conn: &Connection,
    action_id: &str,
    wire_text: &str,
    signature_applied: bool,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let members = {
        let mut stmt = tx.prepare(
            "SELECT member_id, wire_text, signature_applied FROM codex_send_batch_members WHERE leader_id=?1",
        )?;
        let result = stmt
            .query_map([action_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        result
    };
    if !members.is_empty() {
        // 写前明确零投递才能解散；每员恢复自己的冻结正文，不能把整批塞回队首。
        for (member, text, signed) in &members {
            let n = tx.execute("UPDATE codex_actions SET state='queued', route='none', queued_text=?2, signature_applied=?4, \
 frozen_text=NULL, frozen_signature_applied=NULL, zero_write_at=NULL, zero_write_reason=NULL, updated_at=?3 \
 WHERE action_id=?1 AND state='reserved'", params![member, text, now_ms, signed])?;
            if n != 1 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let row = get_row(&tx, member)?.ok_or(rusqlite::Error::InvalidQuery)?;
            super::write_audit::record_conn_checked(
                &tx,
                now_ms,
                &row.device_id,
                &row.device_name,
                "codex",
                &row.thread_id,
                "codex_desktop_ipc",
                "send",
                &audit_summary(&row),
                "requeued_busy",
            )?;
        }
        tx.execute(
            "DELETE FROM codex_send_batch_members WHERE leader_id=?1",
            [action_id],
        )?;
        tx.commit()?;
        return Ok(true);
    }

    // `queued_text` 回填的是**已冻结的最终 wire**——必须同时把签名标志写成具体值，
    // 否则旧行（NULL）下次派发会再按「恒签名」组装，造成双签名/换正文
    // （2026-10-20 第三轮复审 Important）。C03：只有本事务成功提交才清冻结副本与
    // 零写证据——回队是唯一被允许释放载荷屏障的持久事务。
    let n = tx.execute(
        "UPDATE codex_actions SET state = 'queued', route = 'none', queued_text = ?2, \
 signature_applied = ?3, frozen_text = NULL, frozen_signature_applied = NULL, \
 zero_write_at = NULL, zero_write_reason = NULL, updated_at = ?4 \
 WHERE action_id = ?1 AND state = 'reserved'",
        params![action_id, wire_text, signature_applied as i64, now_ms],
    )?;
    if n == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE codex_write_revoke SET claimed_at = NULL WHERE action_id = ?1",
        [action_id],
    )?;
    let Some(row) = get_row(&tx, action_id)? else {
        return Ok(false);
    };
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "codex_desktop_ipc",
        audit_action_of(&row.kind),
        &audit_summary(&row),
        "requeued_busy",
    )?;
    tx.commit()?;
    Ok(true)
}

// =====================================================
// S2：打断后队列持久暂停 + 一次性越队授权（设计 §4.2/§4.3）
// =====================================================
/// 置 Thread 队列暂停（打断端点 `interrupt_pending` 前置档调用）。复审 R-T2 起
/// **按 token 多行共存**：每次打断落自己的行（复合主键 thread_id+pause_token，
/// 同 token 重放幂等——返回 false）。「暂停中 = EXISTS 任意行」由读取侧承载。
/// P3（2026-10-30）：`pause_turn_id` = 本次停止等待的目标回合（expectedTurnId
/// 安全阀）——settle 路径按其终态证据自动清除停止类暂停行；None = 未绑定（保守
/// 保留，仅显式 resume 可清）。
pub(crate) fn set_queue_pause_conn(
    conn: &Connection,
    thread_id: &str,
    pause_reason: &str,
    pause_token: &str,
    pause_turn_id: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "INSERT INTO codex_queue_pause (thread_id, paused_at, pause_reason, pause_token, pause_turn_id) \
 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(thread_id, pause_token) DO NOTHING",
        params![thread_id, now_ms, pause_reason, pause_token, pause_turn_id],
    )?;
    Ok(n > 0)
}

/// P3（2026-10-30）：停止类暂停行 `(pause_token, pause_turn_id)`（见
/// [`stop_pause_rows_conn`]）。
pub(crate) type StopPauseRow = (Option<String>, Option<String>);

const STOP_PAUSE_REASONS: &str =
    "('interrupt_pending','interrupt_accepted','interrupt_uncertain','cancel_pending')";

/// P3（2026-10-30）：该 Thread 的**停止类**暂停行 `(pause_token, pause_turn_id)`，
/// 按 paused_at 升序。停止类档位 = stop/cancel 端点写入的原因码；settle 路径对
/// 每行按其绑定 Turn 的终态证据逐行自动清除（清仍走 [`clear_queue_pause_owned_conn`]
/// ——只动本次核对的 token）。token 为 NULL 的旧行无法按 token 定向清除，保守跳过。
pub(crate) fn stop_pause_rows_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<StopPauseRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT pause_token, pause_turn_id FROM codex_queue_pause \
 WHERE thread_id = ?1 AND pause_reason IN {STOP_PAUSE_REASONS} \
 ORDER BY paused_at ASC, rowid ASC"
    ))?;
    let rows = stmt.query_map([thread_id], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
        ))
    })?;
    rows.collect()
}

/// 读 Thread 暂停状态（None = 无任何暂停行 = 未暂停；Some = **最早行**——首次
/// 暂停时间与原因保留，重复/并发打断不覆盖审计起点）。复审 R-T2：EXISTS 任意
/// 行即暂停——多行共存下后受理打断的保护不再寄居在别人的行上。
pub(crate) fn queue_pause_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Option<(i64, String, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT paused_at, pause_reason, pause_token FROM codex_queue_pause \
 WHERE thread_id = ?1 ORDER BY paused_at ASC, rowid ASC LIMIT 1",
    )?;
    let mut rows = stmt.query_map([thread_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    match rows.next() {
        Some(row) => row.map(Some),
        None => Ok(None),
    }
}

/// 在同一快照中读取最早暂停原因、令牌及该线程是否只剩可随目标终态解除的停止暂停。
pub(crate) fn queue_pause_view_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Option<(String, bool, Option<String>)>> {
    conn.query_row(
        &format!(
            "SELECT pause_reason, NOT EXISTS (
                SELECT 1 FROM codex_queue_pause AS pending WHERE pending.thread_id = ?1 AND (
                    pending.pause_reason NOT IN {STOP_PAUSE_REASONS}
                    OR COALESCE(TRIM(pending.pause_token), '') = ''
                    OR COALESCE(TRIM(pending.pause_turn_id), '') = ''
                )
            ), pause_token FROM codex_queue_pause WHERE thread_id = ?1 ORDER BY paused_at ASC, rowid ASC LIMIT 1"
        ),
        [thread_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
}

/// 终审 R3 + 复审 R-T2：撤回本次打断建立的暂停——**只清本次 token 拥有的行**
///（多行共存下他人 token 的行 / 老库 NULL 行不受影响）。行不存在 → 不动（返回
/// false）。
pub(crate) fn clear_queue_pause_owned_conn(
    conn: &Connection,
    thread_id: &str,
    pause_token: &str,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "DELETE FROM codex_queue_pause \
         WHERE thread_id = ?1 AND pause_token = ?2",
        params![thread_id, pause_token],
    )?;
    Ok(n > 0)
}

/// 建一次性越队授权（绑定具体 action + thread；同 action 重放幂等）。
pub(crate) fn create_bypass_grant_conn(
    conn: &Connection,
    action_id: &str,
    thread_id: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO codex_bypass_grant (action_id, thread_id, granted_at) \
 VALUES (?1, ?2, ?3) ON CONFLICT(action_id) DO NOTHING",
        params![action_id, thread_id, now_ms],
    )?;
    Ok(())
}

/// R06：优先处理授权的「尝试」铸造（幂等 CAS）——
/// * 无行 → 新建 attempt 1（首次授权）；
/// * 有行**未消费** → 不动（同一次授权的重放，不产生新 attempt、不清消费位）；
/// * 有行**已消费** → 重铸为下一 attempt（代际 +1、清 consumed_at）——只有
///   优先处理路径调用本函数，且调用前提是动作仍 queued（= 上一次明确零投递
///   busy 回队；真实写出的行必已离开 queued，到不了这里），即「明确零投递后的
///   下一次用户授权」。旧 attempt 不复活（单行覆盖，代际只进不退）。
pub(crate) fn mint_bypass_grant_conn(
    conn: &Connection,
    action_id: &str,
    thread_id: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO codex_bypass_grant (action_id, thread_id, granted_at, attempt) \
 VALUES (?1, ?2, ?3, 1) \
 ON CONFLICT(action_id) DO UPDATE SET \
 thread_id = ?2, granted_at = ?3, consumed_at = NULL, \
 attempt = codex_bypass_grant.attempt + 1 \
 WHERE codex_bypass_grant.consumed_at IS NOT NULL",
        params![action_id, thread_id, now_ms],
    )?;
    Ok(())
}

/// Task5：优先处理授权铸造的 **attempt 返回变体**——与 [`mint_bypass_grant_conn`]
/// 同一幂等 CAS 语句形态（无行 → attempt 1；未消费行不动；已消费行 → 代际 +1、
/// 清消费位），并在**同一事务内**读回真实 attempt。接管事务须绑定该 attempt 消费
/// 授权与登记 explicit 记录（不得猜测/另查），返回值即
/// [`reserve_with_barrier_takeover_sources_conn`] 的 `grant_attempt` 入参。旧返回
/// `()` 的 mint API 保持不变。
/// Task7：unchecked 旧入口——生产路径已改走 `mint_bypass_grant_attempt_checked_conn`
/// checked 闸；本入口保留给单元测试（签名/语义不变；SQL 主体经
/// `mint_bypass_grant_attempt_in_tx` 与生产共用）。
#[cfg(test)]
pub(crate) fn mint_bypass_grant_attempt_conn(
    conn: &Connection,
    action_id: &str,
    thread_id: &str,
    now_ms: i64,
) -> rusqlite::Result<i64> {
    let tx = conn.unchecked_transaction()?;
    let attempt = mint_bypass_grant_attempt_in_tx(&tx, action_id, thread_id, now_ms)?;
    tx.commit()?;
    Ok(attempt)
}

/// Task7：mint 的 SQL 主体（事务内复用；checked/unchecked 两路共用同一套语句，
/// 不复制两套事务逻辑）。
fn mint_bypass_grant_attempt_in_tx(
    tx: &Transaction,
    action_id: &str,
    thread_id: &str,
    granted_at: i64,
) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO codex_bypass_grant (action_id, thread_id, granted_at, attempt) \
 VALUES (?1, ?2, ?3, 1) \
 ON CONFLICT(action_id) DO UPDATE SET \
 thread_id = ?2, granted_at = ?3, consumed_at = NULL, \
 attempt = codex_bypass_grant.attempt + 1 \
 WHERE codex_bypass_grant.consumed_at IS NOT NULL",
        params![action_id, thread_id, granted_at],
    )?;
    let attempt: i64 = tx.query_row(
        "SELECT attempt FROM codex_bypass_grant WHERE action_id = ?1",
        [action_id],
        |r| r.get(0),
    )?;
    Ok(attempt)
}

/// Task7：最终 mutation 闸的返回分类——`Applied(T)` = validator 通过、mutation
/// 已原子提交（携带原返回值语义）；`StaleIntent` = IMMEDIATE 写事务就绪且前置
/// 只读校验结束后，最终 authorize 现场判定意图已换代/到期 → **回滚零业务
/// mutation**（grant 不新增/不重铸/不消费，explicit/audit 无增量）。
pub(crate) enum CheckedMutation<T> {
    Applied(T),
    StaleIntent,
}

/// Task7：mint 的 checked 变体——取得连接锁 + `BEGIN IMMEDIATE` 等写事务资格
/// 后、首条 grant INSERT/UPDATE 前执行 `authorize`（最终闸；`None` = 意图已
/// 换代/到期 → `StaleIntent`）。`authorize` 返回的时间戳只作本事务 granted_at
/// 审计，不作期限判据（期限由上层 validator 现场单调时刻判定）。旧入口
/// [`mint_bypass_grant_attempt_conn`] 语义/签名不变。
pub(crate) fn mint_bypass_grant_attempt_checked_conn(
    conn: &Connection,
    action_id: &str,
    thread_id: &str,
    previous_attempt: Option<i64>,
    authorize: impl FnOnce() -> Option<i64>,
) -> rusqlite::Result<CheckedMutation<i64>> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if let Some(previous_attempt) = previous_attempt {
        let retryable: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM codex_actions a JOIN codex_bypass_grant g USING(action_id)
             WHERE a.action_id=?1 AND a.thread_id=?2 AND a.state='queued' AND g.thread_id=?2
               AND g.attempt=?3 AND g.consumed_at IS NOT NULL)",
            params![action_id, thread_id, previous_attempt],
            |row| row.get(0),
        )?;
        if !retryable {
            return Ok(CheckedMutation::StaleIntent);
        }
    }
    let Some(granted_at) = authorize() else {
        return Ok(CheckedMutation::StaleIntent);
    };
    let attempt = mint_bypass_grant_attempt_in_tx(&tx, action_id, thread_id, granted_at)?;
    tx.commit()?;
    Ok(CheckedMutation::Applied(attempt))
}

/// CAS 消费授权（写出前恰好一次）：action 与 thread **必须同时匹配**——授权跨
/// thread / 跨 action 一律 false（不存在的授权）。已消费（consumed_at 非 NULL）
/// 再取 = false（重复消费拒绝）。行保留作审计，不删除。
pub(crate) fn consume_bypass_grant_conn(
    conn: &Connection,
    action_id: &str,
    thread_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE codex_bypass_grant SET consumed_at = ?3 \
 WHERE action_id = ?1 AND thread_id = ?2 AND consumed_at IS NULL",
        params![action_id, thread_id, now_ms],
    )?;
    Ok(n > 0)
}

/// C02（R05 残留收口）：停止尝试的持久占有状态机（SQLite 持久，与动作行同生命
/// 周期）。占有（claim）在**首次可能写出 interrupt 之前** CAS 落库，覆盖「writer
/// 已接收/写出帧后 handler 被取消/服务退出」的事后记录盲窗；重放读到占有/未知
/// 记录一律不再发停止帧。
///
/// 列形态（`stop_attempt_state` / `stop_attempt_reason` 两列联合判定）：
/// * `(NULL, NULL)`                    → [`StopAttemptPhase::Fresh`]（未占有，可占有）；
/// * `('claimed', NULL)`               → [`StopAttemptPhase::Claimed`]（已占有、结果未知）；
/// * `('claimed', Some(reason))`       → [`StopAttemptPhase::Unknown`]（占有的结果升级为未知原因）；
/// * `(NULL, Some(reason))`            → [`StopAttemptPhase::Unknown`]（C02 前旧行的兼容识别）；
/// * `('released', _)`                 → [`StopAttemptPhase::Released`]（首写前明确零投递，
///   允许显式新尝试；释放同时清 reason，`_` 仅为防御性容忍）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopAttemptPhase {
    /// 未占有（从未尝试，或上一次明确零投递已释放）——允许占有并发起新停止。
    Fresh,
    /// 已占有、结果未知——重放不得再发停止帧。
    Claimed,
    /// 停止尝试的结果未知（含 C02 前旧行），携带未知原因——重放不得再发停止帧。
    Unknown(String),
    /// 已释放（首写前明确零投递）——允许显式新尝试。
    Released,
}

/// 读停止尝试的占有状态（行不存在 = [`StopAttemptPhase::Fresh`]）。
pub(crate) fn stop_attempt_phase_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<StopAttemptPhase> {
    conn.query_row(
        "SELECT stop_attempt_state, stop_attempt_reason FROM codex_actions WHERE action_id = ?1",
        [action_id],
        |r| {
            Ok(
                match (
                    r.get::<_, Option<String>>(0)?.as_deref(),
                    r.get::<_, Option<String>>(1)?,
                ) {
                    (Some("released"), _) => StopAttemptPhase::Released,
                    (Some("claimed"), None) => StopAttemptPhase::Claimed,
                    (_, Some(reason)) => StopAttemptPhase::Unknown(reason),
                    _ => StopAttemptPhase::Fresh,
                },
            )
        },
    )
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(StopAttemptPhase::Fresh),
        other => Err(other),
    })
}

/// CAS 占有（C02：首帧可能写出之前调用）：`Fresh | Released → Claimed`（同时清
/// 旧 reason——占有行在新尝试开始时不携带上一次的残留）。C02 前旧行（state 为
/// NULL 且 reason 非 NULL = 已记录的未知结果）**不可被占有覆盖**——重放保护对
/// 老数据不放宽。false = 行不在账（并发撤回赢者）/ 已有活跃占有 / 旧行未知记录
/// ——调用方**不得**发起新停止。
pub(crate) fn claim_stop_attempt_conn(
    conn: &Connection,
    action_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE codex_actions SET stop_attempt_state = 'claimed', stop_attempt_reason = NULL, \
         updated_at = ?2 \
         WHERE action_id = ?1 \
           AND ((stop_attempt_state IS NULL AND stop_attempt_reason IS NULL) \
                OR stop_attempt_state = 'released')",
        params![action_id, now_ms],
    )?;
    Ok(n > 0)
}

/// 升级占有的结果为未知原因（C02：仅占有者调用；R05 语义保留——重放按记录的
/// 原因返回既有 Unknown 语义）。false = 占有已不在（不应发生，调用方留痕）。
pub(crate) fn resolve_stop_attempt_unknown_conn(
    conn: &Connection,
    action_id: &str,
    reason: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE codex_actions SET stop_attempt_reason = ?2, updated_at = ?3 \
         WHERE action_id = ?1 AND stop_attempt_state = 'claimed'",
        params![action_id, reason, now_ms],
    )?;
    Ok(n > 0)
}

/// CAS 释放（C02：仅**首写前明确零投递**出口调用；占有者回 `Fresh`——之后的
/// 同 action 显式重试可再次占有并发起停止）。释放同时清 reason（未知/零投递
/// 原因的审计走 write_audit，不滞留占有行）。false = 占有已不在。
pub(crate) fn release_stop_attempt_conn(
    conn: &Connection,
    action_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE codex_actions SET stop_attempt_state = 'released', stop_attempt_reason = NULL, \
         updated_at = ?2 \
         WHERE action_id = ?1 AND stop_attempt_state = 'claimed'",
        params![action_id, now_ms],
    )?;
    Ok(n > 0)
}

/// 落账回执（reserved→终态；非 reserved = Conflict，由上层 StoreError 映射）。
/// **NotSent（明确零投递）在同一 UPDATE（同事务）清 compat fence**——这类动作没有
/// Turn，不等待 Turn 结束；Accepted/Unknown 不动 fence（clear 需终态 + 只读核对证据）。
pub(crate) fn finish_conn(
    conn: &Connection,
    receipt: &ActionReceipt,
    now_ms: i64,
) -> rusqlite::Result<()> {
    // 仅 reserved 可落账（同 permit 恰好一次；重复 finish / 未派发先 finish = Conflict）
    let Some(row) = get_row(conn, &receipt.action_id)? else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    // 原生队列（契约 §2.1 防御守卫）：受理/未知阶段必须保持
    // `compat_outstanding=1`，通用 finish 的 NotSent/AX 分支会误清屏障或把
    // `queued_waiting`/`observed_in_thread` 当普通零投递收尾。本通道只允许专用
    // CAS 结算函数（`settle_native_queue_conn` / `advance_native_queue_phase_conn`）。
    if row.state != ActionState::Reserved
        || row.route == ControlRoute::DesktopUia && row.route != receipt.route
        || row.route == ControlRoute::DesktopNativeQueue
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let receipt_json = serde_json::to_string(receipt)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let state = state_to_str(delivery_to_state(receipt.delivery));
    if row.route == ControlRoute::DesktopUia && receipt.delivery == Delivery::Accepted {
        let may_settle = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM codex_uia_action_phase WHERE action_id = ?1 AND phase = 'submit_attempted')",
            [&receipt.action_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !may_settle {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    let updated = if receipt.delivery == Delivery::NotSent
        || (matches!(
            row.route,
            ControlRoute::DesktopAx | ControlRoute::DesktopUia
        ) && receipt.delivery == Delivery::Accepted)
    {
        // 明确零投递：无 Turn 产生，fence 与落账同事务清除；C03 冻结副本与零写
        // 证据随终态释放（载荷不再有恢复用途）。
        // AX / UIA 确认送达使用只读归因，不接 IPC Turn 栅栏。
        conn.execute(
            "UPDATE codex_actions SET state = ?2, receipt_json = ?3, updated_at = ?4, \
 compat_outstanding = 0, compat_message_id = NULL, compat_turn_id = NULL, \
 compat_rollout_path = NULL, compat_rollout_baseline = NULL, compat_wire_hash = NULL, \
 frozen_text = NULL, frozen_signature_applied = NULL, \
 zero_write_at = NULL, zero_write_reason = NULL \
 WHERE action_id = ?1 AND state = 'reserved'",
            params![receipt.action_id, state, receipt_json, now_ms],
        )?
    } else {
        conn.execute(
            "UPDATE codex_actions SET state = ?2, receipt_json = ?3, updated_at = ?4, \
 frozen_text = NULL, frozen_signature_applied = NULL, \
 zero_write_at = NULL, zero_write_reason = NULL \
 WHERE action_id = ?1 AND state = 'reserved'",
            params![receipt.action_id, state, receipt_json, now_ms],
        )?
    };
    if updated != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

/// S2：**入队前拒绝**的落账（queued → rejected 的 CAS；写尝试从未开始）。用于
/// 设备吊销/原生 pending/队列暂停等「进不了派发」的明确零投递——动作不留在
/// queued（否则会被当作可派发工作重复闸队列），也不虚 reserved。false = 竞态
/// （已离开 queued），绝不覆盖。
pub(crate) fn finish_queued_refusal_conn(
    conn: &Connection,
    receipt: &ActionReceipt,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let receipt_json = serde_json::to_string(receipt)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let n = conn.execute(
        "UPDATE codex_actions SET state = 'rejected', receipt_json = ?2, updated_at = ?3 WHERE action_id = ?1 AND state = 'queued'",
        params![receipt.action_id, receipt_json, now_ms],
    )?;
    Ok(n > 0)
}

/// UIA **零出线拒绝**的可核对墓碑：本请求从未登记、也从未触碰桌面。
///
/// 用于「单飞争用 / 工作线程异常」这类**没有进入编排**的出口。没有账本行时，
/// 手机的只读核对只能得到 404——那不是“未发送”的证据，未决锚会永久锁住发送
/// 入口。这里为原 ID 落一条终态 `rejected` + `NotSent` 回执，并补
/// `codex_uia_action_phase='registered'`，使 `replay_existing_uia_send` / GET
/// 稳定判成「未触及」。
///
/// 与 `insert_reserved_conn_signed` 的区别：
/// * **不检查线程屏障**——此时屏障可能属于另一条在飞动作，与本次零出线无关；
/// * 直接终态，`compat_outstanding=0`，不占 FIFO，不会被调度器当工作取走。
///
/// 同 ID 已存在 → `Ok(None)`；调用方必须回放既有行，绝不覆盖。
// 2026-12-04 复审 P1-C：W4 结案不再经本入口直写墓碑（必须走统一结案事务，
/// 核对用途/原票/冻结摘要）；函数保留给不含 W4 用途的调用方与测试。
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn insert_uia_not_sent_tombstone_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    device_name: &str,
    thread_id: &str,
    payload_hash: &str,
    reason_code: &str,
    now_ms: i64,
) -> rusqlite::Result<Option<ActionRow>> {
    let tx = conn.unchecked_transaction()?;
    let result = insert_uia_not_sent_tombstone_in_tx(
        &tx,
        action_id,
        device_id,
        device_name,
        thread_id,
        payload_hash,
        reason_code,
        now_ms,
    )?;
    if result.is_some() {
        tx.commit()?;
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn insert_uia_not_sent_tombstone_in_tx(
    tx: &rusqlite::Transaction<'_>,
    action_id: &str,
    device_id: &str,
    device_name: &str,
    thread_id: &str,
    payload_hash: &str,
    reason_code: &str,
    now_ms: i64,
) -> rusqlite::Result<Option<ActionRow>> {
    if get_row(tx, action_id)?.is_some() {
        return Ok(None);
    }
    let client_message_id = crate::services::codex_desktop_ipc::types::new_uuid();
    insert_action_conn_signed(
        tx,
        action_id,
        device_id,
        device_name,
        thread_id,
        "send",
        None,
        None,
        payload_hash,
        None,
        None,
        &client_message_id,
        now_ms,
    )?;
    let receipt = ActionReceipt {
        action_id: action_id.to_string(),
        delivery: Delivery::NotSent,
        route: ControlRoute::DesktopUia,
        turn_id: None,
        envelope_id: None,
        reason_code: Some(reason_code.to_string()),
    };
    tx.execute(
        "UPDATE codex_actions SET route = 'desktop_uia' WHERE action_id = ?1",
        [action_id],
    )?;
    if !finish_queued_refusal_conn(tx, &receipt, now_ms)? {
        // 竞态：已被别处推进 → 回滚，调用方回放既有行。
        return Ok(None);
    }
    tx.execute(
        "INSERT INTO codex_uia_action_phase (action_id, phase) VALUES (?1, 'registered')",
        [action_id],
    )?;
    get_row(tx, action_id)
}

pub(crate) struct UiaTicketIdentity<'a> {
    pub action_id: &'a str,
    pub digest: &'a str,
    pub device_id: &'a str,
    pub thread_id: &'a str,
    pub host_id: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UiaTicketStatus {
    Valid,
    Invalid,
    Expired,
}

#[allow(dead_code)]
pub(crate) fn mint_uia_ticket_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    expires_at: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO codex_uia_action_ticket(action_id,digest,device_id,thread_id,host_id,route,expires_at)
         SELECT ?1,?2,?3,?4,?5,'desktop_uia',?6
         WHERE NOT EXISTS(SELECT 1 FROM codex_actions WHERE action_id=?1)",
        params![ticket.action_id,ticket.digest,ticket.device_id,ticket.thread_id,ticket.host_id,expires_at],
    ).and_then(|n| if n == 1 { Ok(()) } else { Err(rusqlite::Error::QueryReturnedNoRows) })
}

fn read_uia_ticket_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
) -> rusqlite::Result<Option<(i64, Option<String>)>> {
    conn.query_row(
        "SELECT expires_at,disposition FROM codex_uia_action_ticket
         WHERE action_id=?1 AND digest=?2 AND device_id=?3 AND thread_id=?4
         AND host_id=?5 AND route='desktop_uia'",
        params![
            ticket.action_id,
            ticket.digest,
            ticket.device_id,
            ticket.thread_id,
            ticket.host_id
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn uia_registered_ticket_matches_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
) -> rusqlite::Result<bool> {
    Ok(read_uia_ticket_conn(conn, ticket)?
        .is_some_and(|(_, status)| status.as_deref() == Some("registered")))
}

pub(crate) fn uia_ticket_status_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    now: i64,
) -> rusqlite::Result<UiaTicketStatus> {
    Ok(match read_uia_ticket_conn(conn, ticket)? {
        Some((expires, None)) if now < expires => UiaTicketStatus::Valid,
        Some((_, Some(state))) if state == "expired" => UiaTicketStatus::Expired,
        Some((_, None)) => UiaTicketStatus::Expired,
        _ => UiaTicketStatus::Invalid,
    })
}

/// 只有这次事务证明「原票 + 持久过期封印 + 确实无行」才能安全结案。
/// 与 POST 共用 SQLite IMMEDIATE 写锁，时钟回拨也不能使封印失效。
// Windows 上 GET/POST 已统一走 `resolve_expired_uia_action_conn`；本入口保留给
// 非 Windows 兜底分支与 DAO 回归用例。
#[allow(dead_code)]
pub(crate) fn close_expired_uia_ticket_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    now: i64,
) -> rusqlite::Result<bool> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if get_row(&tx, ticket.action_id)?.is_some()
        || uia_ticket_status_conn(&tx, ticket, now)? != UiaTicketStatus::Expired
    {
        return Ok(false);
    }
    tx.execute(
        "UPDATE codex_uia_action_ticket SET disposition='expired' WHERE action_id=?1 AND disposition IS NULL",
        [ticket.action_id],
    )?;
    tx.commit()?;
    Ok(true)
}

// ============================================================
// Windows 官方 Codex App 原生队列票据（契约 §2.2，T1）
//
// 独立于 `codex_uia_action_ticket`（后者 CHECK (route='desktop_uia') 不动）。
// 明文 token 绝不落库，只存域分离 SHA-256；`disposition` 新票为 NULL，
// 过期只允许 NULL → 'expired' 的单调封印。
// ============================================================

/// 原生队列票据身份（与 UIA 票据同形；摘要由调用方按域分离计算）。
#[allow(dead_code)]
pub(crate) struct NativeQueueTicketIdentity<'a> {
    pub action_id: &'a str,
    pub digest: &'a str,
    pub device_id: &'a str,
    pub thread_id: &'a str,
    pub host_id: &'a str,
}

/// 一次票据读回的冻结事实。
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct NativeQueueTicketRow {
    pub host_generation: String,
    pub package_version: String,
    pub cli_version: String,
    pub expires_at: i64,
    pub disposition: Option<String>,
}

/// 签发一行原生队列票据。拒绝覆盖已有 `codex_actions` 行（不抢既有动作身份）。
#[allow(dead_code)]
pub(crate) fn mint_native_queue_ticket_conn(
    conn: &Connection,
    ticket: &NativeQueueTicketIdentity<'_>,
    host_generation: &str,
    package_version: &str,
    cli_version: &str,
    expires_at: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO codex_native_queue_ticket(action_id,digest,device_id,thread_id,host_id,
            host_generation,package_version,cli_version,route,expires_at)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,'desktop_native_queue',?9
         WHERE NOT EXISTS(SELECT 1 FROM codex_actions WHERE action_id=?1)",
        params![
            ticket.action_id,
            ticket.digest,
            ticket.device_id,
            ticket.thread_id,
            ticket.host_id,
            host_generation,
            package_version,
            cli_version,
            expires_at
        ],
    )
    .and_then(|n| {
        if n == 1 {
            Ok(())
        } else {
            Err(rusqlite::Error::QueryReturnedNoRows)
        }
    })
}

/// 按「动作 ID + 票据摘要 + 设备 + 线程 + 宿主」精确读回票据事实。
///
/// 任一不符即 `None`（零泄露：不区分「不存在」与「归属不符」）。
#[allow(dead_code)]
pub(crate) fn read_native_queue_ticket_conn(
    conn: &Connection,
    ticket: &NativeQueueTicketIdentity<'_>,
) -> rusqlite::Result<Option<NativeQueueTicketRow>> {
    conn.query_row(
        "SELECT host_generation,package_version,cli_version,expires_at,disposition
         FROM codex_native_queue_ticket
         WHERE action_id=?1 AND digest=?2 AND device_id=?3 AND thread_id=?4
         AND host_id=?5 AND route='desktop_native_queue'",
        params![
            ticket.action_id,
            ticket.digest,
            ticket.device_id,
            ticket.thread_id,
            ticket.host_id
        ],
        |row| {
            Ok(NativeQueueTicketRow {
                host_generation: row.get(0)?,
                package_version: row.get(1)?,
                cli_version: row.get(2)?,
                expires_at: row.get(3)?,
                disposition: row.get(4)?,
            })
        },
    )
    .optional()
}

/// 过期封印：只允许 `disposition IS NULL` 的行一次性置 `'expired'`（单调，不覆盖）。
#[allow(dead_code)]
pub(crate) fn mark_native_queue_ticket_expired_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE codex_native_queue_ticket SET disposition='expired'
         WHERE action_id=?1 AND disposition IS NULL",
        [action_id],
    )
}

/// 单次 `IMMEDIATE` 事务内完成的票据检查/过期封印结论（契约 §4.2 第 12 行）。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum NativeQueueTicketInspection {
    /// 无行，或归属/摘要/路由不符（零泄露：不区分不存在与不属于本请求）；
    /// 亦覆盖「未封印票但派发写权已撤销」（零写、不封印、不报 `not_sent`）。
    NotFound,
    /// 本机批准已撤销或当前设备失效（事务内复核）：零写、零封印、零读回，
    /// handler 统一映射 `403`（不得凭事务外批准结论封印过期票）。
    AuthRevoked,
    /// 已被写前事务登记（`registered`）：绝不改写 `expired`，也绝不返 `not_sent`。
    AlreadyRegistered,
    /// 已封印过期（`expired`）：幂等返回 `not_sent`，不再写。
    AlreadyExpired,
    /// 本次事务内刚把 `NULL` 置为 `expired` 并提交成功。
    ExpiredNow,
    /// 未过期且仍可继续后续完整资格/代际/版本复核。
    Active(NativeQueueTicketRow),
}

/// **原子**票据检查与过期封印（T1c-2 复审 P1-6）。
///
/// 读与条件写合并在**单次 `IMMEDIATE` 事务**内：
/// * 无行/归属不符 → `NotFound`（零写）；
/// * `registered` → `AlreadyRegistered`（零写，绝不覆盖）；
/// * `expired` → `AlreadyExpired`（零写，幂等）；
/// * `NULL && now >= expires_at` → 同事务 `UPDATE ... WHERE disposition IS NULL`，
///   影响行数必须恰为 1，提交成功才返回 `ExpiredNow`；任一错误或行数不符都回滚
///   并向上报错（handler 映射为 `503 nq_ticket_store_unavailable`）。
// P1-4 确定性测试停点（B0 空壳；B3 保留/微调位置）：handler 预检通过后、DAO
// `IMMEDIATE` 事务开始之前触发——供测试在此窗口撤销本机批准或推进时钟，证明
// 封印判据只消费事务内复核结果、不复用事务外结论。单次 `take()` 后执行，不残留。
#[cfg(all(test, windows))]
static TEST_BEFORE_TICKET_INSPECT_TX_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(all(test, windows))]
pub(crate) fn install_test_before_ticket_inspect_tx_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_BEFORE_TICKET_INSPECT_TX_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = hook;
}

#[cfg(all(test, windows))]
fn run_test_before_ticket_inspect_tx_hook() {
    let hook = TEST_BEFORE_TICKET_INSPECT_TX_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}
#[cfg(any(windows, target_os = "macos"))]
/// 原生队列票据原子到期封印（仅当 `now >= expires_at` 且恰更新 1 行时返回 `Ok(true)`）。
///
/// 失权（撤回批准/设备失效）不得调用本函数；更新行数不为 1 时返回 `Err`，绝不降级为 `not_sent`。
#[allow(dead_code)]
pub(crate) fn seal_native_queue_ticket_if_expired_in_tx(
    tx: &rusqlite::Transaction<'_>,
    action_id: &str,
    now: i64,
    expires_at: i64,
) -> rusqlite::Result<bool> {
    if now < expires_at {
        return Ok(false);
    }
    let updated = tx.execute(
        "UPDATE codex_native_queue_ticket SET disposition='expired'
         WHERE action_id=?1 AND disposition IS NULL",
        [action_id],
    )?;
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(true)
}

/// 到期封印的统一事务内守卫结论（GET/POST 预检、冻结入口与慢读之后共用）。
///
/// 判据顺序（**全部在同一 `IMMEDIATE` 事务内**）：本机批准 → 事务内实时时钟 →
/// 当前设备有效性 → 适用动作写权 → 到期封印。任一失权都返回拒绝（零写），
/// 调用方必须整事务回滚。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum NativeQueueTicketSeal {
    /// 本机批准已撤销或批准设备与请求设备不符：零写回滚。
    ApprovalRevoked,
    /// 派发写权已撤销（`codex_write_revoke.revoked_at` 非空）：零写回滚。
    WriteRevoked,
    /// 当前设备已失效（吊销/超期）：零写回滚。
    DeviceInvalid,
    /// 未被拒绝但尚未到期：零写，可继续后续只读复核。
    NotExpired,
    /// 仍获准且确实到期：恰更新一行 `NULL → 'expired'`。
    Sealed,
}

/// 到期封印的**统一事务内守卫**：先核批准/时钟/设备/写权，再按同一事务内
/// 实时时钟封印。
///
/// 判据顺序与结论：
/// * 本机批准已撤销（`approved` 闭包在事务内复核）→
///   [`NativeQueueTicketSeal::ApprovalRevoked`]（零写）；
/// * 事务内现采 `now_source`，当前设备失效 → [`NativeQueueTicketSeal::DeviceInvalid`]（零写）；
/// * 写权已撤销 → [`NativeQueueTicketSeal::WriteRevoked`]（零写）；
/// * 未到期 → [`NativeQueueTicketSeal::NotExpired`]（零写，保留读回）；
/// * 仍获准且确实到期 → 由 [`seal_native_queue_ticket_if_expired_in_tx`] 严格
///   更新一行并返回 [`NativeQueueTicketSeal::Sealed`]；0 行/存储错误上抛 `Err`，
///   绝不降级为 `not_sent`。
///
/// 批准闭包与时钟一律在事务内消费：绝不复用 handler 事务外的批准结论或旧采样
/// 时间（P1-4：消除「预检通过 → 事务开始」之间的撤权/时钟越界竞态）。
#[cfg(any(windows, target_os = "macos"))]
#[allow(dead_code)]
pub(crate) fn seal_native_queue_ticket_if_write_right_intact_expired_in_tx(
    tx: &rusqlite::Transaction<'_>,
    action_id: &str,
    device_id: &str,
    expires_at: i64,
    approved: &dyn Fn(&Connection) -> bool,
    now_source: &dyn Fn() -> i64,
) -> rusqlite::Result<NativeQueueTicketSeal> {
    use NativeQueueTicketSeal::*;
    if !approved(tx) {
        return Ok(ApprovalRevoked);
    }
    let now = now_source();
    if !crate::remote::pairing::device_valid(tx, device_id, now) {
        return Ok(DeviceInvalid);
    }
    if has_write_revoke_conn(tx, action_id)? {
        return Ok(WriteRevoked);
    }
    if seal_native_queue_ticket_if_expired_in_tx(tx, action_id, now, expires_at)? {
        Ok(Sealed)
    } else {
        Ok(NotExpired)
    }
}

/// **原子**票据检查与过期封印（T1c-2 复审 P1-6；Task 4 / P1-4 统一守卫）。
///
/// 读、认证复核与条件写合并在**单次 `IMMEDIATE` 事务**内（P1-4：批准闭包与
/// 时钟一律在事务内消费，绝不复用 handler 事务外结论）：
/// * 事务内先采当下时钟并复核本机批准 + 当前设备 → 任一不成立 `AuthRevoked`
///   （零写回滚；绝不封印 `NULL` 票，也绝不把旧票投影为 `not_sent`）；
/// * 无行/归属不符 → `NotFound`（零写）；
/// * `registered` → `AlreadyRegistered`（零写，绝不覆盖）；
/// * `expired` → `AlreadyExpired`（零写，幂等；**不查写权**——仅撤动作写权、
///   设备仍认证/批准时按归属正常只读读回）；
/// * `NULL` → 统一守卫
///   [`seal_native_queue_ticket_if_write_right_intact_expired_in_tx`]：写权已撤
///   → `NotFound`（零写、零 `not_sent`）；未到期 → `Active`；仍获准且确实到期
///   → 同事务恰更新一行并提交，返回 `ExpiredNow`。任一错误或行数不符都回滚并
///   向上报错（handler 映射为 `503 nq_ticket_store_unavailable`），绝不伪报
///   未发送。
#[cfg(any(windows, target_os = "macos"))]
#[allow(dead_code)]
pub(crate) fn inspect_or_expire_native_queue_ticket_conn(
    conn: &Connection,
    ticket: &NativeQueueTicketIdentity<'_>,
    approved: &dyn Fn(&Connection) -> bool,
    now_source: &dyn Fn() -> i64,
) -> rusqlite::Result<NativeQueueTicketInspection> {
    // P1-4 测试停点：在开启 `IMMEDIATE` 事务之前触发（handler 预检通过后、
    // 事务开始前）；契约要求事务内复核批准与时钟，故停点必须留在事务前。
    #[cfg(all(test, windows))]
    run_test_before_ticket_inspect_tx_hook();
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    // 事务内先采实时时钟并复核认证：任何失权都零写回滚，不读票、不封印。
    let now = now_source();
    if !approved(&tx) || !crate::remote::pairing::device_valid(&tx, ticket.device_id, now) {
        return Ok(NativeQueueTicketInspection::AuthRevoked);
    }
    let Some(row) = read_native_queue_ticket_conn(&tx, ticket)? else {
        return Ok(NativeQueueTicketInspection::NotFound);
    };
    match row.disposition.as_deref() {
        Some("registered") => Ok(NativeQueueTicketInspection::AlreadyRegistered),
        // 已封印票按归属读回：认证/批准已在上方证明，此处不查写权（零写）。
        Some("expired") => Ok(NativeQueueTicketInspection::AlreadyExpired),
        Some(_) => Ok(NativeQueueTicketInspection::NotFound),
        None => match seal_native_queue_ticket_if_write_right_intact_expired_in_tx(
            &tx,
            ticket.action_id,
            ticket.device_id,
            row.expires_at,
            approved,
            now_source,
        )? {
            NativeQueueTicketSeal::Sealed => {
                tx.commit()?;
                Ok(NativeQueueTicketInspection::ExpiredNow)
            }
            NativeQueueTicketSeal::NotExpired => Ok(NativeQueueTicketInspection::Active(row)),
            // 失权（本机批准撤销/设备失效）：零写回滚，handler 统一 403。
            NativeQueueTicketSeal::ApprovalRevoked | NativeQueueTicketSeal::DeviceInvalid => {
                Ok(NativeQueueTicketInspection::AuthRevoked)
            }
            // 仅写权撤销：零写拒绝，绝不把 NULL 封印为 expired，
            // 也不投影过期/not_sent（同形 404，零泄露）。
            NativeQueueTicketSeal::WriteRevoked => Ok(NativeQueueTicketInspection::NotFound),
        },
    }
}

/// 同线程是否存在未决跨通道屏障。
///
/// GET 签票与 POST 复核共用；屏障在场一律零写拒绝（契约 §4.2 第 10 行）。
///
/// 判据（任一成立即屏障在场）：
/// * `compat_outstanding=1` 且未被强制释放；
/// * `state IN ('queued','reserved')`——排队/占用中的动作同样可能尚未结算，
///   不能因为兼容位为 0 就放行新消息（T1c-2 复审 P1-1）。
#[allow(dead_code)]
pub(crate) fn native_queue_dispatch_barrier_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codex_actions
         WHERE thread_id=?1
           AND (
               (compat_outstanding=1 AND barrier_force_released_at IS NULL)
               OR state = 'reserved'
               OR (state = 'queued' AND route != 'desktop_native_queue')
           ))",
        [thread_id],
        |row| row.get(0),
    )
}

#[allow(dead_code)]
pub(crate) fn native_queue_dispatch_barrier_except_action_conn(
    conn: &Connection,
    thread_id: &str,
    action_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codex_actions
         WHERE thread_id=?1
           AND action_id != ?2
           AND (
               (compat_outstanding=1 AND barrier_force_released_at IS NULL)
               OR state = 'reserved'
               OR (state = 'queued' AND route != 'desktop_native_queue')
           ))",
        params![thread_id, action_id],
        |row| row.get(0),
    )
}

#[allow(dead_code)]
pub(crate) fn has_active_in_flight_nq_turn_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM codex_actions a
            JOIN codex_native_queue_actions q ON q.action_id = a.action_id
            WHERE a.thread_id = ?1
              AND a.route = 'desktop_native_queue'
              AND a.compat_outstanding = 1
              AND a.barrier_force_released_at IS NULL
              AND q.phase IN ('queued_waiting', 'observed_in_thread')
        )",
        [thread_id],
        |row| row.get(0),
    )
}

/// 入本地队专用屏障：仅在存在真正结果未知/异常或非 NQ 的未决动作时阻塞入本地队；
/// 正常在跑的 `desktop_native_queue` 回合（`queued_waiting` / `observed_in_thread`）
/// 允许继续把下一条消息排入 Tuvis 本地队列（不绕过派发屏障，只允许入本地队）。
pub(crate) fn native_queue_local_enqueue_blocked_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM codex_actions a
            WHERE a.thread_id = ?1
              AND (
                  (
                      a.compat_outstanding = 1
                      AND a.barrier_force_released_at IS NULL
                      AND NOT (
                          a.route = 'desktop_native_queue'
                          AND EXISTS (
                              SELECT 1 FROM codex_native_queue_actions q
                              WHERE q.action_id = a.action_id
                                AND q.phase IN ('queued_waiting', 'observed_in_thread')
                          )
                      )
                  )
                  OR (
                      a.state = 'reserved'
                      AND NOT (
                          a.route = 'desktop_native_queue'
                          AND EXISTS (
                              SELECT 1 FROM codex_native_queue_actions q
                              WHERE q.action_id = a.action_id
                                AND q.phase IN ('queued_waiting', 'observed_in_thread')
                          )
                      )
                  )
                  OR (a.state = 'queued' AND a.route != 'desktop_native_queue')
              )
        )",
        [thread_id],
        |row| row.get(0),
    )
}

/// 仅释放因 `nq_turn_aborted`（明确已送达后被用户/宿主中止）遗留的原生队列硬屏障。
/// 绝不触碰 `nq_rollout_malformed`、`nq_host_generation_changed`、`nq_ambiguous_user_messages`
/// 等真正未知异常的屏障。
pub(crate) fn release_aborted_nq_barriers_conn(
    conn: &Connection,
    thread_id: &str,
    now: i64,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE codex_actions
         SET compat_outstanding = 0,
             barrier_force_released_at = ?2,
             updated_at = ?2
         WHERE thread_id = ?1
           AND route = 'desktop_native_queue'
           AND state = 'unknown'
           AND compat_outstanding = 1
           AND barrier_force_released_at IS NULL
           AND EXISTS (
               SELECT 1 FROM codex_native_queue_actions q
               WHERE q.action_id = codex_actions.action_id
                 AND q.reason_code = 'nq_turn_aborted'
           )",
        params![thread_id, now],
    )
}

/// 仅清除因打断流程写入的 `interrupt_pending` 自动临时暂停行，绝不清除用户手动暂停。
pub(crate) fn clear_interrupt_pending_pause_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM codex_queue_pause
         WHERE thread_id = ?1 AND pause_reason = 'interrupt_pending'",
        [thread_id],
    )
}

#[allow(dead_code, clippy::large_enum_variant)]
pub(crate) enum LocalQueueEnqueueOutcome {
    Enqueued { row: ActionRow, position: usize },
    BarrierPresent,
    DeviceRefused,
    TicketInvalid,
}

#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn enqueue_native_queue_local_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    device_name: &str,
    thread_id: &str,
    host_id: &str,
    ticket_digest: &str,
    payload_hash: &str,
    raw_text: &str,
    now_ms: i64,
) -> rusqlite::Result<LocalQueueEnqueueOutcome> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !crate::remote::pairing::device_valid(&tx, device_id, now_ms) {
        return Ok(LocalQueueEnqueueOutcome::DeviceRefused);
    }
    if native_queue_local_enqueue_blocked_conn(&tx, thread_id)? {
        return Ok(LocalQueueEnqueueOutcome::BarrierPresent);
    }
    let updated_ticket = tx.execute(
        "UPDATE codex_native_queue_ticket SET disposition='registered' \
         WHERE action_id=?1 AND digest=?2 AND device_id=?3 AND thread_id=?4 \
           AND host_id=?5 AND route='desktop_native_queue' AND disposition IS NULL",
        params![action_id, ticket_digest, device_id, thread_id, host_id],
    )?;
    if updated_ticket != 1 {
        return Ok(LocalQueueEnqueueOutcome::TicketInvalid);
    }
    let client_message_id = crate::services::codex_desktop_ipc::types::new_uuid();
    tx.execute(
        "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
         request_key, context_token, payload_hash, client_message_id, state, route, \
         queued_text, signature_applied, created_at, updated_at, compat_outstanding) \
         VALUES (?1, ?2, ?3, ?4, 'send', NULL, NULL, ?5, ?6, 'queued', \
         'desktop_native_queue', ?7, NULL, ?8, ?8, 0)",
        params![
            action_id,
            device_id,
            device_name,
            thread_id,
            payload_hash,
            client_message_id,
            raw_text,
            now_ms,
        ],
    )?;
    let Some(row) = get_row(&tx, action_id)? else {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    };
    let pos: i64 = tx.query_row(
        "SELECT COUNT(*) FROM codex_actions \
         WHERE thread_id = ?1 AND state = 'queued' AND kind = 'send' AND seq <= ?2",
        params![thread_id, row.seq],
        |r| r.get(0),
    )?;
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        device_id,
        device_name,
        "codex",
        thread_id,
        "desktop_native_queue",
        "codex_local_enqueue",
        &audit_summary(&row),
        "queued",
    )?;
    tx.commit()?;
    Ok(LocalQueueEnqueueOutcome::Enqueued {
        row,
        position: usize::try_from(pos).unwrap_or(1),
    })
}

/// Both paths check the same device/thread/state against one database snapshot.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NativeEditRefusal {
    DeviceRefused,
    AlreadyClaimed,
    NotFound,
    Stale,
    RevisionRequired,
}

type NativeEditResult<T> = rusqlite::Result<Result<T, NativeEditRefusal>>;

fn native_edit_source(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    now_ms: i64,
) -> NativeEditResult<(ActionRow, String)> {
    use sha2::{Digest, Sha256};
    if !crate::remote::pairing::device_valid_checked(conn, device_id, now_ms)? {
        return Ok(Err(NativeEditRefusal::DeviceRefused));
    }
    let Some(row) = get_row(conn, action_id)? else {
        return Ok(Err(NativeEditRefusal::NotFound));
    };
    if row.device_id != device_id
        || row.thread_id != thread_id
        || row.route != ControlRoute::DesktopNativeQueue
        || row.kind != "send"
    {
        return Ok(Err(NativeEditRefusal::NotFound));
    }
    if row.state != ActionState::Queued || row.queued_text.is_none() {
        return Ok(Err(NativeEditRefusal::AlreadyClaimed));
    }
    // enqueue/edit and their redacted audit entry always commit together. Audit IDs
    // are durable AUTOINCREMENT, unlike wall time or payload hashes under A→B→A.
    // A pre-audit row starts at 0; its first edit creates a real audit ID.
    let audit_id: i64 = conn.query_row(
        "SELECT COALESCE(MAX(id),0) FROM write_audit
         WHERE device_id=?1 AND session_id=?2 AND channel='desktop_native_queue'
           AND action IN ('codex_local_enqueue','codex_local_edit') AND summary=?3",
        params![device_id, thread_id, audit_summary(&row)],
        |r| r.get(0),
    )?;
    let mut version = Sha256::new();
    version.update(row.seq.to_be_bytes());
    version.update(audit_id.to_be_bytes());
    version.update(row.payload_hash.as_bytes());
    let revision = version
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Ok((row, revision)))
}

pub(crate) fn native_queue_edit_source_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    now_ms: i64,
) -> NativeEditResult<(String, String)> {
    let tx = conn.unchecked_transaction()?;
    let result = native_edit_source(&tx, action_id, device_id, thread_id, now_ms)?
        .map(|(row, rev)| (row.queued_text.expect("checked queued body"), rev));
    tx.commit()?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn edit_native_queue_local_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    new_text: &str,
    new_payload_hash: &str,
    expected_revision: Option<&str>,
    now_ms: i64,
) -> NativeEditResult<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let (row, revision) = match native_edit_source(&tx, action_id, device_id, thread_id, now_ms)? {
        Ok(value) => value,
        Err(r) => return Ok(Err(r)),
    };
    match expected_revision {
        None | Some("") => return Ok(Err(NativeEditRefusal::RevisionRequired)),
        Some(r) if r != revision => return Ok(Err(NativeEditRefusal::Stale)),
        _ => {}
    }
    let updated = tx.execute(
        "UPDATE codex_actions SET queued_text = ?1, payload_hash = ?2, updated_at = ?3 \
         WHERE action_id = ?4 AND device_id = ?5 AND thread_id = ?6 \
           AND route = 'desktop_native_queue' AND state = 'queued'",
        params![
            new_text,
            new_payload_hash,
            now_ms,
            action_id,
            device_id,
            thread_id
        ],
    )?;
    if updated != 1 {
        return Ok(Err(NativeEditRefusal::AlreadyClaimed));
    }
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "desktop_native_queue",
        "codex_local_edit",
        &audit_summary(&row),
        "queued",
    )?;
    tx.commit()?;
    Ok(Ok(()))
}

#[allow(dead_code)]
pub(crate) fn threads_with_native_queue_local_work_conn(
    conn: &Connection,
) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT thread_id FROM codex_actions \
         WHERE route = 'desktop_native_queue' AND state = 'queued' AND kind = 'send' \
         ORDER BY thread_id ASC",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

#[allow(dead_code)]
pub(crate) fn next_native_queue_local_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Option<ActionRow>> {
    let sql = format!(
        "SELECT {COLS} FROM codex_actions \
         WHERE thread_id = ?1 AND route = 'desktop_native_queue' \
           AND state = 'queued' AND kind = 'send' \
         ORDER BY seq ASC LIMIT 1"
    );
    conn.query_row(&sql, [thread_id], row_action).optional()
}

pub(crate) fn native_queue_thread_barrier_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codex_actions
         WHERE thread_id=?1
           AND (
               (compat_outstanding=1 AND barrier_force_released_at IS NULL)
               OR state IN ('queued', 'reserved')
           ))",
        [thread_id],
        |row| row.get(0),
    )
}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum UiaTicketRegistration {
    Reserved,
    NotSent,
    Existing,
    Occupied,
    /// 该 action 已有 W4 持久用途行，但本次请求没有走 W4 验拒发分支：
    /// 拒绝普通登记，绝不能把 W4 动作写成普通 `Reserved`。
    W4Purpose,
    Ticket(UiaTicketStatus),
}

/// `w4_verify_refusal` 必须由 **W4 验拒发分支**显式传入 `true`；普通 W1/W2
/// 发送（含零写拒绝）一律传 `false`。用途判定与动作登记在同一 IMMEDIATE
/// 事务内完成，避免「查时无用途 → 写时用途已冻结」的竞态。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn register_ticketed_uia_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    device_name: &str,
    payload_hash: &str,
    zero_write_reason: Option<&str>,
    w4_verify_refusal: bool,
    now: i64,
) -> rusqlite::Result<UiaTicketRegistration> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    // 用途检查必须先于已有行回放；普通拒绝也不能绕过 W4 的身份校验。
    if !w4_verify_refusal && read_uia_w4_purpose_conn(&tx, ticket.action_id)?.is_some() {
        return Ok(UiaTicketRegistration::W4Purpose);
    }
    if get_row(&tx, ticket.action_id)?.is_some() {
        return Ok(UiaTicketRegistration::Existing);
    }
    let status = uia_ticket_status_conn(&tx, ticket, now)?;
    if status != UiaTicketStatus::Valid {
        if status == UiaTicketStatus::Expired {
            tx.execute(
                "UPDATE codex_uia_action_ticket SET disposition='expired' WHERE action_id=?1 AND disposition IS NULL",
                [ticket.action_id],
            )?;
            tx.commit()?;
        }
        return Ok(UiaTicketRegistration::Ticket(status));
    }
    if !crate::remote::pairing::device_valid(&tx, ticket.device_id, now) {
        return Ok(UiaTicketRegistration::Ticket(UiaTicketStatus::Invalid));
    }
    let result = if let Some(reason) = zero_write_reason {
        if insert_uia_not_sent_tombstone_in_tx(
            &tx,
            ticket.action_id,
            ticket.device_id,
            device_name,
            ticket.thread_id,
            payload_hash,
            reason,
            now,
        )?
        .is_none()
        {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        UiaTicketRegistration::NotSent
    } else {
        let message_id = crate::services::codex_desktop_ipc::types::new_uuid();
        if insert_reserved_in_tx(
            &tx,
            ticket.action_id,
            ticket.device_id,
            device_name,
            ticket.thread_id,
            "send",
            None,
            None,
            payload_hash,
            None,
            None,
            &message_id,
            ControlRoute::DesktopUia,
            now,
        )?
        .is_none()
        {
            return Ok(UiaTicketRegistration::Occupied);
        }
        UiaTicketRegistration::Reserved
    };
    let updated = tx.execute(
        "UPDATE codex_uia_action_ticket SET disposition='registered' WHERE action_id=?1 AND disposition IS NULL",
        [ticket.action_id],
    )?;
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    tx.commit()?;
    Ok(result)
}

/// W4 本机验拒发用途冻结行（`codex_uia_w4_purpose`）。
///
/// 该行在 prepare 真正写桌面稿之前落库；它比进程内 `Round`/`PreparedDraft` 活得
/// 更久，是跨重启的**用途权威源**：同一 action 的后续 POST 只能被持久结案为
/// NotSent，绝不进入普通 UIA 发送链。
#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UiaW4PurposeRow {
    pub action_id: String,
    pub device_id: String,
    pub thread_id: String,
    pub host_id: String,
    pub payload_digest: String,
    /// 冻结时原票的摘要。`None` = 本列上线前的旧行（未绑定原票），旧行不得凭
    /// 旧票结案；新行一律由 [`bind_uia_w4_purpose_conn`] 在同一事务内写入。
    pub ticket_digest: Option<String>,
    /// T6 P1-1：手机 bind 写入的原草稿元组。`None` = 旧行（新列上线前写入），
    /// 不反推、不可再认领/走普通路由/授权 prepare/clear。
    pub draft_generation: Option<String>,
    pub draft_revision: Option<i64>,
    pub purpose_revision: Option<i64>,
    pub expires_at: i64,
}

/// 行是否具备 T6 P1-1 完整绑定元组。旧行（任一新列为 NULL）一律不满足。
#[cfg(windows)]
pub(crate) fn uia_w4_purpose_has_binding(row: &UiaW4PurposeRow) -> bool {
    row.purpose_revision.is_some()
        && row
            .draft_generation
            .as_deref()
            .is_some_and(|generation| !generation.is_empty())
        && row.draft_revision.is_some()
}

#[cfg(windows)]
fn read_uia_w4_purpose_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<UiaW4PurposeRow>> {
    conn.query_row(
        "SELECT action_id, device_id, thread_id, host_id, payload_digest, ticket_digest, \
                draft_generation, draft_revision, purpose_revision, expires_at \
         FROM codex_uia_w4_purpose WHERE action_id=?1 AND purpose='w4_verify_refusal'",
        [action_id],
        |row| {
            Ok(UiaW4PurposeRow {
                action_id: row.get(0)?,
                device_id: row.get(1)?,
                thread_id: row.get(2)?,
                host_id: row.get(3)?,
                payload_digest: row.get(4)?,
                ticket_digest: row.get(5)?,
                draft_generation: row.get(6)?,
                draft_revision: row.get(7)?,
                purpose_revision: row.get(8)?,
                expires_at: row.get(9)?,
            })
        },
    )
    .optional()
}

/// 只读查询用途行（POST 入口先查它决定是否允许普通发送链；不写任何东西）。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn uia_w4_purpose_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<UiaW4PurposeRow>> {
    read_uia_w4_purpose_conn(conn, action_id)
}

/// T6 P1-1：手机 `bind` 的用途行 CAS 插入结果。
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum UiaW4BindOutcome {
    /// 首次登记成功；携带服务端用途修订（首次恒为 1）。
    Bound(i64),
    /// 完整元组一致：幂等回同一修订，不续期、不覆写。
    Idempotent(i64),
    /// 同 actionId 已有不同用途元组/普通登记抢先。
    Conflict,
    /// 原票缺失/错票/已登记/已过期/已封印。
    TicketInvalid,
}

/// T6 P1-1：`bind` 的 CAS 插入（同一 SQLite IMMEDIATE 事务）。
///
/// 判定顺序：
/// 1. 已有用途行：完整元组（设备/宿主/线程/冻结原票摘要/草稿代际/代内修订/正文
///    摘要/截止）逐项一致且已是新绑定 → `Idempotent(修订)`（不续期）；否则
///    `Conflict`（含旧行 NULL 不得再认领）；
/// 2. 无用途行：事务内按 actionId 核对原票摘要/设备/线程/宿主/路由、仍开放
///    （`disposition IS NULL`）且未过期；
/// 3. 动作尚未登记（普通登记抢先 → `Conflict`）；
/// 4. 插入用途行，`purpose_revision=1`、`expires_at=min(请求截止, 原票截止)`。
///
/// 调用方必须只把 `Bound`/`Idempotent` 当作可继续；其余分支零写。
#[cfg(windows)]
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn bind_uia_w4_purpose_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    host_id: &str,
    ticket_digest: &str,
    draft_generation: &str,
    draft_revision: i64,
    payload_digest: &str,
    expires_at: i64,
    now: i64,
) -> rusqlite::Result<UiaW4BindOutcome> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if let Some(row) = read_uia_w4_purpose_conn(&tx, action_id)? {
        // 幂等比较用**有效截止**（与首次插入时的 `min(请求, 原票)` 同口径），
        // 手机重试携带原票墙钟（可能略大于票表值）仍应回同一修订。
        let ticket_expires_at: Option<i64> = tx
            .query_row(
                "SELECT expires_at FROM codex_uia_action_ticket \
                 WHERE action_id=?1 AND digest=?2 AND device_id=?3 AND thread_id=?4 \
                 AND host_id=?5 AND route='desktop_uia'",
                params![action_id, ticket_digest, device_id, thread_id, host_id],
                |row| row.get(0),
            )
            .optional()?;
        tx.commit()?;
        let requested_expires_at = ticket_expires_at
            .map(|ticket_expires| expires_at.min(ticket_expires))
            .unwrap_or(expires_at);
        let same = uia_w4_purpose_has_binding(&row)
            && row.device_id == device_id
            && row.thread_id == thread_id
            && row.host_id == host_id
            && row.ticket_digest.as_deref() == Some(ticket_digest)
            && row.draft_generation.as_deref() == Some(draft_generation)
            && row.draft_revision == Some(draft_revision)
            && row.payload_digest == payload_digest
            && row.expires_at == requested_expires_at;
        return Ok(match (same, row.purpose_revision) {
            (true, Some(revision)) => UiaW4BindOutcome::Idempotent(revision),
            _ => UiaW4BindOutcome::Conflict,
        });
    }
    // 原票必须仍开放且属于本次 action/设备/线程/宿主；摘要由服务端域分离计算，
    // 调用方只传摘要，明文 token 绝不落库。
    let ticket: Option<i64> = tx
        .query_row(
            "SELECT expires_at FROM codex_uia_action_ticket \
             WHERE action_id=?1 AND digest=?2 AND device_id=?3 AND thread_id=?4 \
             AND host_id=?5 AND route='desktop_uia' AND disposition IS NULL",
            params![action_id, ticket_digest, device_id, thread_id, host_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(ticket_expires_at) = ticket else {
        tx.commit()?;
        return Ok(UiaW4BindOutcome::TicketInvalid);
    };
    let effective_expires_at = expires_at.min(ticket_expires_at);
    if ticket_expires_at <= now || effective_expires_at <= now {
        tx.commit()?;
        return Ok(UiaW4BindOutcome::TicketInvalid);
    }
    if get_row(&tx, action_id)?.is_some() {
        tx.commit()?;
        return Ok(UiaW4BindOutcome::Conflict);
    }
    tx.execute(
        "INSERT INTO codex_uia_w4_purpose \
           (action_id,device_id,thread_id,host_id,payload_digest,ticket_digest, \
            draft_generation,draft_revision,purpose_revision,expires_at,purpose,created_at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,1,?9,'w4_verify_refusal',?10)",
        params![
            action_id,
            device_id,
            thread_id,
            host_id,
            payload_digest,
            ticket_digest,
            draft_generation,
            draft_revision,
            effective_expires_at,
            now
        ],
    )?;
    tx.commit()?;
    Ok(UiaW4BindOutcome::Bound(1))
}

/// 带 W4 持久用途的动作的**统一结案判定**（同一 SQLite IMMEDIATE 事务）。
///
/// 判定顺序（任何一步不符都零写返回，绝不先写“从未登记”）：
/// 1. 无用途行 → [`NotPurpose`](UiaW4Resolution::NotPurpose)；
/// 2. 用途行设备/线程/宿主与本次票据不符 → `Invalid`；
/// 3. 用途行冻结的原票摘要缺失（旧行）或与本次票据不一致 → `Invalid`
///    （错票/旧行永远不能结案）；
/// 4. 调用方给了正文摘要（POST）时必须与冻结摘要相等 → 否则 `Invalid`；
/// 5. 必须存在同 action/digest/设备/线程/宿主/路由的原票行 → 缺票 `Invalid`；
/// 6. 未到 `min(原票截止, 用途冻结截止)` → `Active`（零写；verify 入口可按
///    只验拒语义绕过该等待，见 [`settle_uia_w4_purpose_refusal_conn`]）；
/// 7. 已到截止：已有动作行时只允许同身份 `reserved` CAS 为 NotSent；同身份终态
///    返回 `Existing`（零写回放）；其他身份/状态 `Invalid`（零写不覆盖）；
///    无动作行时**仅新绑定行**（[`uia_w4_purpose_has_binding`]）按冻结的正文
///    摘要写 NotSent 墓碑并置原票 `registered`；旧行零写 `Invalid`，不升级。
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UiaW4Resolution {
    /// 没有 W4 用途行：普通 UIA 链路完全不变。
    NotPurpose,
    /// 用途行命中且未到截止：零写，调用方可继续 W4 验拒发分支。
    Active,
    /// 同身份动作行已是终态：零写，回放既有事实。
    Existing,
    /// 本事务已持久结案并提交（墓碑或 reserved→NotSent）。
    Settled,
    /// 错票/缺票/正文或身份不符/动作行状态不可收束：零写拒绝。
    Invalid,
}

#[cfg(windows)]
impl UiaW4Resolution {
    /// 事务是否已确认结案（本次写入或既有终态），调用方才能回放既有行。
    pub(crate) fn settled(self) -> bool {
        matches!(self, Self::Existing | Self::Settled)
    }
}

#[cfg(windows)]
fn mark_uia_ticket_registered(
    tx: &rusqlite::Transaction<'_>,
    ticket: &UiaTicketIdentity<'_>,
) -> rusqlite::Result<()> {
    let updated = tx.execute(
        "UPDATE codex_uia_action_ticket SET disposition='registered' \
         WHERE action_id=?1 AND digest=?2 AND device_id=?3 AND thread_id=?4 \
         AND host_id=?5 AND route='desktop_uia'",
        params![
            ticket.action_id,
            ticket.digest,
            ticket.device_id,
            ticket.thread_id,
            ticket.host_id
        ],
    )?;
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn resolve_uia_w4_terminal_in_tx(
    tx: &rusqlite::Transaction<'_>,
    ticket: &UiaTicketIdentity<'_>,
    payload_digest: Option<&str>,
    device_name: &str,
    reason_code: &str,
    now: i64,
    // T6 P1-1 `verify_refusal`：只验拒入口不需要等待“用途截止”，可在仍 Active
    // 时就地持久本轮拒绝；过期/GET 等既有入口保持 false（未到截止零写 Active）。
    settle_when_active: bool,
    // T6 P1-1：verify_refusal 只验拒、**不消费原票**——结案时不把 disposition
    // 置 registered；过期/普通 W4 结案保持既有“消费原票”语义。
    consume_ticket: bool,
) -> rusqlite::Result<UiaW4Resolution> {
    let Some(purpose) = read_uia_w4_purpose_conn(tx, ticket.action_id)? else {
        return Ok(UiaW4Resolution::NotPurpose);
    };
    if purpose.device_id != ticket.device_id
        || purpose.thread_id != ticket.thread_id
        || purpose.host_id != ticket.host_id
    {
        return Ok(UiaW4Resolution::Invalid);
    }
    // 冻结时绑定原票摘要：旧行（NULL）不可结案；同 action/设备/线程下重新
    // 签发的另一张票也不能结案本用途行。
    let Some(frozen_ticket) = purpose.ticket_digest.as_deref() else {
        return Ok(UiaW4Resolution::Invalid);
    };
    if frozen_ticket.is_empty() || frozen_ticket != ticket.digest {
        return Ok(UiaW4Resolution::Invalid);
    }
    // POST 必须提交与冻结一致的正文摘要；GET 没有正文，只核对票/身份。
    if let Some(digest) = payload_digest {
        if digest != purpose.payload_digest {
            return Ok(UiaW4Resolution::Invalid);
        }
    }
    // 同 action/digest/设备/线程/宿主/路由的原票必须存在；缺票不得结案。
    let Some((ticket_expires_at, _)) = read_uia_ticket_conn(tx, ticket)? else {
        return Ok(UiaW4Resolution::Invalid);
    };
    if !settle_when_active && now < ticket_expires_at.min(purpose.expires_at) {
        return Ok(UiaW4Resolution::Active);
    }
    let bound = uia_w4_purpose_has_binding(&purpose);
    match get_row(tx, ticket.action_id)? {
        Some(row) => {
            let same_identity = row.device_id == ticket.device_id
                && row.thread_id == ticket.thread_id
                && row.kind == "send"
                && row.route == ControlRoute::DesktopUia
                && row.payload_hash == purpose.payload_digest;
            if !same_identity {
                return Ok(UiaW4Resolution::Invalid);
            }
            match row.state {
                ActionState::Reserved => {
                    // 旧行（新列 NULL）不得再结案写入；只允许既存终态零写回放。
                    if !bound {
                        return Ok(UiaW4Resolution::Invalid);
                    }
                    let receipt = ActionReceipt {
                        action_id: ticket.action_id.to_string(),
                        delivery: Delivery::NotSent,
                        route: ControlRoute::DesktopUia,
                        turn_id: None,
                        envelope_id: None,
                        reason_code: Some(reason_code.to_string()),
                    };
                    finish_conn(tx, &receipt, now)?;
                    if consume_ticket {
                        mark_uia_ticket_registered(tx, ticket)?;
                    }
                    Ok(UiaW4Resolution::Settled)
                }
                // 未派发行的 W4 动作不应存在；不猜、不覆盖。
                ActionState::Queued => Ok(UiaW4Resolution::Invalid),
                // 已是终态：零写，回放既有事实（旧行也允许原权限只读回放）。
                _ => Ok(UiaW4Resolution::Existing),
            }
        }
        None => {
            // 旧行（新列 NULL）不得补造终态；只占用、零写拒绝。
            if !bound {
                return Ok(UiaW4Resolution::Invalid);
            }
            // 无动作行：按冻结摘要写 NotSent 墓碑（即使原票已被过期封印，W4
            // 动作也不能消失），并把原票置 registered 供后续带票回放。
            if insert_uia_not_sent_tombstone_in_tx(
                tx,
                ticket.action_id,
                ticket.device_id,
                device_name,
                ticket.thread_id,
                &purpose.payload_digest,
                reason_code,
                now,
            )?
            .is_none()
            {
                // 竞态：同 ID 刚被别处写入。整笔回滚，调用方重读。
                return Ok(UiaW4Resolution::Invalid);
            }
            if consume_ticket {
                mark_uia_ticket_registered(tx, ticket)?;
            }
            Ok(UiaW4Resolution::Settled)
        }
    }
}

/// POST 用的统一结案入口：判定与写入在同一 IMMEDIATE 事务内完成。
///
/// `Ok(Invalid | Active | NotPurpose)` 分支零写（事务回滚）；只有 `Settled`
/// 提交。调用方在 `settled()` 为 true 时才能回放既有行。
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_uia_w4_terminal_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    payload_digest: Option<&str>,
    device_name: &str,
    reason_code: &str,
    now: i64,
) -> rusqlite::Result<UiaW4Resolution> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let resolution = resolve_uia_w4_terminal_in_tx(
        &tx,
        ticket,
        payload_digest,
        device_name,
        reason_code,
        now,
        false,
        true,
    )?;
    if resolution == UiaW4Resolution::Settled {
        tx.commit()?;
    }
    Ok(resolution)
}

/// T6 P1-1 `verify_refusal` 的持久拒绝 CAS：只验拒、不建 Reserved 发送行。
///
/// 与 [`resolve_uia_w4_terminal_conn`] 共用同一判定（用途行完整新绑定、冻结原票
/// 摘要、正文摘要、设备/线程/宿主、原票行），但不等待用途截止，并允许在无动作行
/// 时写 NotSent 墓碑。调用方必须已在本轮**精确临时稿在场**时取得持久拒绝理由。
/// 旧行（新列 NULL）→ `Invalid`（零写，不升级）。
#[cfg(windows)]
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn settle_uia_w4_purpose_refusal_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    payload_digest: &str,
    device_name: &str,
    reason_code: &str,
    now: i64,
) -> rusqlite::Result<UiaW4Resolution> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let resolution = resolve_uia_w4_terminal_in_tx(
        &tx,
        ticket,
        Some(payload_digest),
        device_name,
        reason_code,
        now,
        true,
        // 只验拒不消费原票：手机之后仍可用原票 GET 核对；手机无权授权清理。
        false,
    )?;
    if resolution == UiaW4Resolution::Settled {
        tx.commit()?;
    }
    Ok(resolution)
}

/// 带 W4 持久用途的动作只允许结案为 NotSent（旧签名入口，委托统一事务判定）。
///
/// 返回 `true` 表示账本已有可回放的动作行（本次写入或既有终态）。
// 2026-12-04 复审 P1-C 起，生产 POST 直接使用 `resolve_uia_w4_terminal_conn`
// 取得分类；本入口仅保留给需要 bool 语义的既有调用方/测试，语义与统一事务一致。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn settle_uia_w4_not_sent_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    device_name: &str,
    payload_hash: &str,
    reason_code: &str,
    now: i64,
) -> rusqlite::Result<bool> {
    Ok(resolve_uia_w4_terminal_conn(
        conn,
        ticket,
        Some(payload_hash),
        device_name,
        reason_code,
        now,
    )?
    .settled())
}

/// 进程重启后同一 W4 票的首个 POST：单飞锁内发现的 `reserved` 行只可能来自
/// 已退出进程（在飞任务持锁），按持久用途收束为 NotSent。终态/无行不动。
///
/// 同一事务内核对用途行、冻结原票摘要、原票行与动作行身份/正文；任一项不符
/// 零写返回 false，绝不借用途行收束无关动作。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn settle_stale_uia_w4_reserved_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    receipt: &ActionReceipt,
    now: i64,
) -> rusqlite::Result<bool> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let Some(purpose) = read_uia_w4_purpose_conn(&tx, ticket.action_id)? else {
        return Ok(false);
    };
    if purpose.device_id != ticket.device_id
        || purpose.thread_id != ticket.thread_id
        || purpose.host_id != ticket.host_id
    {
        return Ok(false);
    }
    let Some(frozen_ticket) = purpose.ticket_digest.as_deref() else {
        return Ok(false);
    };
    if frozen_ticket.is_empty() || frozen_ticket != ticket.digest {
        return Ok(false);
    }
    if read_uia_ticket_conn(&tx, ticket)?.is_none() {
        return Ok(false);
    }
    let Some(row) = get_row(&tx, ticket.action_id)? else {
        return Ok(false);
    };
    if row.device_id != ticket.device_id
        || row.thread_id != ticket.thread_id
        || row.kind != "send"
        || row.route != ControlRoute::DesktopUia
        || row.state != ActionState::Reserved
        || row.payload_hash != purpose.payload_digest
        || receipt.action_id != ticket.action_id
    {
        return Ok(false);
    }
    finish_conn(&tx, receipt, now)?;
    mark_uia_ticket_registered(&tx, ticket)?;
    tx.commit()?;
    Ok(true)
}

/// GET 用的统一判定结果。
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum UiaExpiredResolution {
    /// 无用途行，且已按既有规则封印（原票匹配、过期、事务内无行）。
    NeverRegistered,
    /// 无用途行，但不满足封印条件（非过期/错票/已有行）。
    NotSealed,
    /// W4 用途动作已结案（事务确认）：回放既有行。
    W4Settled,
    /// W4 用途动作仍 Active：零写，只读核对应报“处理中”。
    W4Active,
    /// 错票/缺票/身份不符/旧行未绑定：零写，不得封印原票。
    Invalid,
}

/// GET 的只读核对入口：**同一 IMMEDIATE 事务**内先判 W4 用途，再决定通用过期封印。
///
/// * 无用途行：保持原 `close_expired_uia_ticket_conn` 行为（匹配的原票 + 过期 +
///   无行 → 封印并返回 `NeverRegistered`）；
/// * 有用途行：按 [`resolve_uia_w4_terminal_in_tx`] 同一判定返回
///   `W4Settled`/`W4Active`/`Invalid`，绝不先写“从未登记”，也不得封印原票。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn resolve_expired_uia_action_conn(
    conn: &Connection,
    ticket: &UiaTicketIdentity<'_>,
    payload_digest: Option<&str>,
    device_name: &str,
    reason_code: &str,
    now: i64,
) -> rusqlite::Result<UiaExpiredResolution> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if read_uia_w4_purpose_conn(&tx, ticket.action_id)?.is_none() {
        if get_row(&tx, ticket.action_id)?.is_some()
            || uia_ticket_status_conn(&tx, ticket, now)? != UiaTicketStatus::Expired
        {
            return Ok(UiaExpiredResolution::NotSealed);
        }
        // 与 `close_expired_uia_ticket_conn` 同语义：已 matched 的过期原票即使
        // 已被上一次 GET/POST 封印（disposition 已是 expired），本事务仍证明
        // “匹配原票 + 过期 + 无行”，重复封印是幂等的。
        tx.execute(
            "UPDATE codex_uia_action_ticket SET disposition='expired' WHERE action_id=?1 AND disposition IS NULL",
            [ticket.action_id],
        )?;
        tx.commit()?;
        return Ok(UiaExpiredResolution::NeverRegistered);
    }
    let resolution = resolve_uia_w4_terminal_in_tx(
        &tx,
        ticket,
        payload_digest,
        device_name,
        reason_code,
        now,
        false,
        // GET/过期封印入口保持既有“结案即消费原票”语义。
        true,
    )?;
    if resolution == UiaW4Resolution::Settled {
        tx.commit()?;
    }
    Ok(match resolution {
        UiaW4Resolution::Settled | UiaW4Resolution::Existing => UiaExpiredResolution::W4Settled,
        UiaW4Resolution::Active => UiaExpiredResolution::W4Active,
        UiaW4Resolution::Invalid | UiaW4Resolution::NotPurpose => UiaExpiredResolution::Invalid,
    })
}

/// 当前原票（无论 registered/开放）的截止时间；`expired` 封印或行缺失 → None。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn current_uia_ticket_expires_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    host_id: &str,
) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT expires_at FROM codex_uia_action_ticket \
         WHERE action_id=?1 AND device_id=?2 AND thread_id=?3 AND host_id=?4 \
         AND route='desktop_uia' AND disposition IS NOT 'expired'",
        params![action_id, device_id, thread_id, host_id],
        |row| row.get(0),
    )
    .optional()
}

/// F0 置前副作用事实：只读取「该动作是否曾记录过可能置前」。
///
/// 记录本身表示**可能已调用** `SetForegroundWindow`（调用前先落库），不是
/// 置前成功证据；成功与否由现场回查决定。
#[allow(dead_code)]
pub(crate) fn uia_foreground_attempted_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codex_uia_foreground_attempt WHERE action_id = ?1)",
        [action_id],
        |row| row.get::<_, bool>(0),
    )
}

/// T1 末端写许可（T4 4.3 消费）：在真正 `SetValue` / `Invoke` 之前复核本动作的
/// 实时资格。单条 SELECT 在同一只读快照内回答，不持写事务：
///
/// * 行必须仍是**同一设备、同一线程**的 `send` 动作且路由为 `desktop_uia`；
/// * 仍处于 `reserved`、屏障未释放（`compat_outstanding=1` 且
///   `barrier_force_released_at IS NULL`）；
/// * 设备未吊销且 `last_seen_at` 在配对 TTL 内；
/// * 线程未被持久暂停。
///
/// 返回 `Err(code)` 时调用方必须让对应底层调用为零，并按实际阶段落账。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn uia_final_write_permit_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    now: i64,
) -> rusqlite::Result<Result<(), &'static str>> {
    type PermitRow = (
        String,
        String,
        String,
        String,
        i64,
        Option<i64>,
        i64,
        i64,
        bool,
    );
    let row: Option<PermitRow> = conn
        .query_row(
            "SELECT a.device_id, a.thread_id, a.kind, a.state, a.compat_outstanding, \
                    a.barrier_force_released_at, \
                    COALESCE(d.revoked, 1), COALESCE(d.last_seen_at, 0), \
                    EXISTS(SELECT 1 FROM codex_queue_pause p WHERE p.thread_id = a.thread_id) \
             FROM codex_actions a LEFT JOIN remote_devices d ON d.id = a.device_id \
             WHERE a.action_id = ?1 AND a.route = 'desktop_uia'",
            [action_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        owner_device,
        owner_thread,
        kind,
        state,
        compat_outstanding,
        barrier_released_at,
        revoked,
        last_seen_at,
        paused,
    )) = row
    else {
        return Ok(Err("uia_action_not_owned"));
    };
    if owner_device != device_id || owner_thread != thread_id || kind != "send" {
        return Ok(Err("uia_action_not_owned"));
    }
    if state != "reserved" || compat_outstanding != 1 || barrier_released_at.is_some() {
        return Ok(Err("uia_barrier_lost"));
    }
    if revoked != 0 || now.saturating_sub(last_seen_at) > crate::remote::pairing::DEVICE_TTL_MS {
        return Ok(Err("device_revoked"));
    }
    if paused {
        return Ok(Err("uia_queue_paused"));
    }
    Ok(Ok(()))
}

/// `verified_complete` 核销事实 = 其运行屏障（compat_outstanding 槽位）已随核销**永久
/// 消化**。与 `barrier_force_released_at` 同类的**单调守卫**：所有会把 out 0→1 的既有
/// 写点必须带 `NOT EXISTS` 本谓词（已核销源不得复活屏障；真实回执事实仍可补记）。
/// explicit takeover 记录**不**匹配本谓词（仅对目标 attempt 生效，不是全局豁免）。
const VERIFIED_RESOLVED_PREDICATE: &str = "EXISTS (SELECT 1 FROM codex_barrier_resolutions r \
     WHERE r.source_action_id = codex_actions.action_id AND r.reason = 'verified_complete')";

/// S3 迟到证据归账（设计 §5.3「迟到证据只更新对应原动作、同一证据只收敛一次」）：
/// RPC 超时后迟到的有效回执，把**仍可收敛**的动作（reserved / unknown）CAS 到真实
/// 终态。已终态（accepted/rejected/cancelled）→ `false`（证据已被消费过一次，不覆盖
/// 不改写）。Accepted with turnId / unknown 升级臂同步重绑 Turn 屏障（保守屏障 →
/// 绑定身份）；Rejected 臂清屏障（无 Turn 产生）。人工解除过的行不回置屏障（单调性，
/// 与 [`finish_with_turn_barrier_conn`] 同守卫）；verified 核销在册的源动作同样不回置
/// （Task2 单调守卫），其真实回执走核销补记臂（事实不丢，屏障列不动）。
pub(crate) fn finish_late_result_conn(
    conn: &Connection,
    receipt: &ActionReceipt,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let active_answer =
        get_row(conn, &receipt.action_id)?.is_some_and(|row| row.is_active_async_answer());
    let receipt_json = serde_json::to_string(receipt)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let state = state_to_str(delivery_to_state(receipt.delivery));
    if active_answer {
        let n = conn.execute(
            "UPDATE codex_actions SET state=?2, receipt_json=?3, updated_at=?4, \
             frozen_text = NULL, frozen_signature_applied = NULL, \
             zero_write_at = NULL, zero_write_reason = NULL \
             WHERE action_id=?1 AND state IN ('reserved','unknown')",
            params![receipt.action_id, state, receipt_json, now_ms],
        )?;
        if receipt.delivery == Delivery::UnknownDelivery {
            clear_write_claim_conn(conn, &receipt.action_id)?;
        }
        return Ok(n > 0);
    }
    // 同文兼容核对只清屏障，不改变 Unknown。迟到回执可补投递事实，已清的普通发送屏障保持清除。
    const CLEARED_NATIVE_SEND: &str =
        "kind = 'send' AND route = 'desktop_ipc' AND state = 'unknown' AND compat_outstanding = 0";
    let n = match receipt.delivery {
        // 明确拒绝（迟到才知道的拒绝）：无 Turn 产生，清屏障；C03 终态释放
        // 冻结载荷与零写证据（不再有恢复用途）。
        Delivery::Rejected => conn.execute(
            "UPDATE codex_actions SET state = ?2, receipt_json = ?3, updated_at = ?4, compat_outstanding = 0, compat_turn_id = NULL, frozen_text = NULL, frozen_signature_applied = NULL, zero_write_at = NULL, zero_write_reason = NULL WHERE action_id = ?1 AND state IN ('reserved', 'unknown') AND barrier_force_released_at IS NULL",
            params![receipt.action_id, state, receipt_json, now_ms],
        )?,
        // Accepted / Unknown：accepted 绑 Turn 身份（unknown 保守屏障语义不变）；
        // verified 核销在册的源动作被主臂排除（不得 out0→1）
        _ => {
            let main_arm = format!(
                "UPDATE codex_actions SET state = ?2, receipt_json = ?3, updated_at = ?4, compat_outstanding = 1, compat_turn_id = ?5, frozen_text = NULL, frozen_signature_applied = NULL, zero_write_at = NULL, zero_write_reason = NULL WHERE action_id = ?1 AND state IN ('reserved', 'unknown') AND barrier_force_released_at IS NULL AND NOT ({CLEARED_NATIVE_SEND}) AND NOT {}",
                VERIFIED_RESOLVED_PREDICATE
            );
            let n = conn.execute(
                &main_arm,
                params![
                    receipt.action_id,
                    state,
                    receipt_json,
                    now_ms,
                    receipt.turn_id
                ],
            )?;
            if n == 0 {
                // 已清障的普通发送和 verified 核销只补投递事实，保留屏障及绑定槽原值。
                let resolved_arm = format!(
                    "UPDATE codex_actions SET state = ?2, receipt_json = ?3, updated_at = ?4, \
                     frozen_text = NULL, frozen_signature_applied = NULL, \
                     zero_write_at = NULL, zero_write_reason = NULL \
                     WHERE action_id = ?1 AND state IN ('reserved', 'unknown') \
                     AND ({CLEARED_NATIVE_SEND} OR {VERIFIED_RESOLVED_PREDICATE})"
                );
                conn.execute(
                    &resolved_arm,
                    params![receipt.action_id, state, receipt_json, now_ms],
                )?
            } else {
                n
            }
        }
    };
    // 复审 round 4（V2）：迟到回执把动作收成 unknown（reserved → unknown）同为
    // 收尾——claim 演进（清除）；accepted/rejected 终态无后继需求、不清（幂等无害）
    if receipt.delivery == Delivery::UnknownDelivery {
        clear_write_claim_conn(conn, &receipt.action_id)?;
    }
    if n > 0 {
        return Ok(true);
    }
    // S4 补记臂：人工继续/人工解除过的行（barrier_force_released_at 在册）——
    // **迟到真实结果仍可补记**（设计 §6.2「旧动作迟到后可补记真实结果」），只更新
    // state/receipt_json，**绝不触碰屏障**（单调性：不得复活已解除的运行屏障）。
    let n2 = conn.execute(
        "UPDATE codex_actions SET state = ?2, receipt_json = ?3, updated_at = ?4 WHERE action_id = ?1 AND state IN ('reserved', 'unknown') AND barrier_force_released_at IS NOT NULL",
        params![receipt.action_id, state, receipt_json, now_ms],
    )?;
    if n2 > 0 {
        return Ok(true);
    }
    // 同动作、同回合的正式回显可补记一次真实 RPC 信封，保留屏障与绑定。
    // 返回 false，调用方无需重新结算或通知。
    if receipt.delivery == Delivery::Accepted
        && receipt
            .envelope_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
    {
        if let Some(turn_id) = receipt
            .turn_id
            .as_deref()
            .filter(|turn| !turn.trim().is_empty())
        {
            conn.execute(
                "UPDATE codex_actions SET receipt_json = ?3, updated_at = ?4 \
                 WHERE action_id = ?1 AND kind = 'send' AND route = 'desktop_ipc' \
                 AND state = 'accepted' AND json_valid(receipt_json) \
                 AND json_extract(receipt_json, '$.actionId') = ?1 \
                 AND json_extract(receipt_json, '$.turnId') = ?2 \
                 AND json_extract(receipt_json, '$.reasonCode') = ?5 \
                 AND json_extract(receipt_json, '$.envelopeId') IS NULL",
                params![
                    receipt.action_id,
                    turn_id,
                    receipt_json,
                    now_ms,
                    crate::services::codex_control::READ_VERIFY_REASON
                ],
            )?;
        }
    }
    Ok(false)
}

/// 正式回显按动作、线程、客户端消息身份和回合归属执行 CAS。
/// Unknown 可确认送达，只补绑仍在册的屏障。显式核对已取写权的 Reserved 时，
/// 与回执一起登记原派发的屏障。人工解除及 verified_complete 核销行由真实 RPC 补记。
/// 返回 `Some` 表示本次确认写入成功，布尔值表示写入时是否有屏障可补绑。
pub(crate) fn finish_formal_echo_conn(
    conn: &Connection,
    receipt: &ActionReceipt,
    thread_id: &str,
    client_message_id: &str,
    allow_reserved: bool,
    now_ms: i64,
) -> rusqlite::Result<Option<bool>> {
    let Some(turn_id) = receipt
        .turn_id
        .as_deref()
        .filter(|turn| !turn.trim().is_empty())
    else {
        return Ok(None);
    };
    let receipt_json = serde_json::to_string(receipt)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let (barrier_update, state_guard) = if allow_reserved {
        (
            "compat_turn_id = ?4, compat_outstanding = 1",
            "state = 'reserved' AND EXISTS (SELECT 1 FROM codex_write_revoke w \
             WHERE w.action_id = codex_actions.action_id AND w.claimed_at IS NOT NULL AND w.revoked_at IS NULL)",
        )
    } else {
        (
            "compat_turn_id = CASE WHEN compat_outstanding = 1 THEN ?4 ELSE compat_turn_id END",
            "state = 'unknown'",
        )
    };
    let sql = format!(
        "UPDATE codex_actions SET state = 'accepted', receipt_json = ?2, updated_at = ?3, \
         {barrier_update} WHERE action_id = ?1 \
         AND thread_id = ?5 AND client_message_id = ?6 AND kind = 'send' \
         AND route = 'desktop_ipc' AND client_message_id != '' AND ({state_guard}) \
         AND (compat_turn_id IS NULL OR compat_turn_id = ?4) \
         AND barrier_force_released_at IS NULL AND NOT {VERIFIED_RESOLVED_PREDICATE} \
         RETURNING compat_outstanding = 1"
    );
    // 读到 RETURNING 首行后仍须执行到 SQLITE_DONE，才能确认提交成功。
    conn.prepare(&sql)?
        .query_one(
            params![
                receipt.action_id,
                receipt_json,
                now_ms,
                turn_id,
                thread_id,
                client_message_id
            ],
            |row| row.get(0),
        )
        .optional()
}

/// 落账回执**与** Turn 顺序屏障同一 UPDATE 原子持久化（2026-10-17 复审 C1.3）：
/// A 路独立派发任务的唯一落账点——Accepted 绑 turn 身份（None = 保守屏障），
/// UnknownDelivery 存未知关联的保守屏障。单语句原子性确保「已接受/未知但无屏障」
/// 窗口不存在（等待者取消/进程退出均不再丢屏障）。仅 reserved 可落账。
/// `barrier_force_released_at IS NULL` 守卫（2026-10-19）：人工解除过的行不再回置
/// 屏障（单调性；该行必为终态，正常不可达，守卫使不变量结构化）；verified 核销
/// 在册的源动作同样被主臂排除（Task2 单调守卫），其真实回执走核销补记臂（事实
/// 不丢，屏障列不动）。
pub(crate) fn finish_with_turn_barrier_conn(
    conn: &Connection,
    receipt: &ActionReceipt,
    turn_id: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let Some(row) = get_row(conn, &receipt.action_id)? else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    if row.state != ActionState::Reserved {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if row.is_active_async_answer() {
        return finish_conn(conn, receipt, now_ms);
    }
    let receipt_json = serde_json::to_string(receipt)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let state = state_to_str(delivery_to_state(receipt.delivery));
    let main_arm = format!(
        "UPDATE codex_actions SET state = ?2, receipt_json = ?3, updated_at = ?4, \
 compat_outstanding = 1, compat_message_id = NULL, compat_turn_id = ?5, \
 zero_write_at = NULL, zero_write_reason = NULL \
 WHERE action_id = ?1 AND state = 'reserved' \
 AND barrier_force_released_at IS NULL AND NOT {}",
        VERIFIED_RESOLVED_PREDICATE
    );
    // C03：Unknown/Accepted 终态**保留冻结载荷**（frozen_text 不清）——未知结果的
    // 原文是人工核对与屏障核销的证据；只清零写证据（终态不再自动回队）。
    let n = conn.execute(
        &main_arm,
        params![receipt.action_id, state, receipt_json, now_ms, turn_id],
    )?;
    if n == 0 {
        // Task2 核销补记臂：verified 在册（未人工解除）的源动作——落账事实保留，
        // 运行屏障列一律不动（out 不复活、turn 绑定不改）。C03 零写证据同样清除。
        let resolved_arm = format!(
            "UPDATE codex_actions SET state = ?2, receipt_json = ?3, updated_at = ?4, \
             zero_write_at = NULL, zero_write_reason = NULL \
 WHERE action_id = ?1 AND state = 'reserved' AND {}",
            VERIFIED_RESOLVED_PREDICATE
        );
        conn.execute(
            &resolved_arm,
            params![receipt.action_id, state, receipt_json, now_ms],
        )?;
    }
    // 复审 round 4（V2）：Unknown 收尾 ⇒ 在途尝试结束——claim 演进（清除），
    // 人工继续的唯一后继出口不被已收尾的旧尝试永久堵死
    if receipt.delivery == Delivery::UnknownDelivery {
        clear_write_claim_conn(conn, &receipt.action_id)?;
    }
    Ok(())
}

// =====================================================
// Task2（2026-11-11 队列占位与强制插队 TDD）：屏障核销 / 强制插队接管
// =====================================================
// 两入口均为**单事务**（unchecked_transaction + 全 SQL 在闭包内，不嵌套锁不跨
// await）：任何一步失败整事务回滚（含 SQLite 注入故障——rusqlite 错误原样传播，
// 不 map 掩盖）。核销事实不含正文/题干/答案/原始帧；真实终态证明与设备权限由
// 上层负责（DAO 不 RPC 不查 book，不从这里发送任何 Frame）。

/// auto verified 屏障核销：证据 Turn 确认的完成事实（上层负责实际终态证明）。
///
/// 单事务语义：核对源存在 + thread 归属一致（`scope` = 本机 Thread 复合键）+
/// 非空真实证据 Turn → 写**唯一** verified 记录（同源唯一，partial unique index
/// 兜底并发）→ 同事务清该源运行屏障（仅 `compat_outstanding`；state、人工 force
/// 时间、receipt 一律不动）。`true` = 本次核销生效，**或**幂等复核到同一已核销
/// 事实（同 thread 同证据 Turn；不覆写旧记录的 host/evidence/时间）。源不存在 /
/// thread 不符 / 证据为空 / 同源不同证据或 scope 的冲突记录 → `Err`（不得冒当
/// 成功）。已取得写权且仍 Reserved 的普通 IPC 发送暂缓首次核销，返回 `false`。
pub(crate) fn resolve_barrier_verified_conn(
    conn: &Connection,
    scope: &ThreadKey,
    source_action_id: &str,
    evidence_turn_id: &str,
    resolved_at: i64,
) -> rusqlite::Result<bool> {
    resolve_barrier_verified_inner(
        conn,
        scope,
        source_action_id,
        evidence_turn_id,
        resolved_at,
        false,
    )
}

/// 仅消费显式停止时保存的证据。写事务内重新核对已接受的原生发送及其回合绑定。
pub(crate) fn resolve_stopped_send_verified_conn(
    conn: &Connection,
    scope: &ThreadKey,
    source_action_id: &str,
    evidence_turn_id: &str,
    resolved_at: i64,
) -> rusqlite::Result<bool> {
    resolve_barrier_verified_inner(
        conn,
        scope,
        source_action_id,
        evidence_turn_id,
        resolved_at,
        true,
    )
}

fn resolve_barrier_verified_inner(
    conn: &Connection,
    scope: &ThreadKey,
    source_action_id: &str,
    evidence_turn_id: &str,
    resolved_at: i64,
    require_bound_send: bool,
) -> rusqlite::Result<bool> {
    // 前置：证据 Turn 非空（「真实」由上层证明，DAO 只挡结构性空值）
    if evidence_turn_id.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let tx = conn.unchecked_transaction()?;
    // scope 有效：源存在且归属给定 thread
    let source: Option<(String, bool)> = tx
        .query_row(
            "SELECT thread_id, kind = 'send' AND route = 'desktop_ipc' AND state = 'reserved' \
             AND EXISTS (SELECT 1 FROM codex_write_revoke w WHERE w.action_id = codex_actions.action_id \
                         AND w.claimed_at IS NOT NULL AND w.revoked_at IS NULL) \
             FROM codex_actions WHERE action_id = ?1",
            [source_action_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((source_thread, reserved_writer)) = source else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    if source_thread != scope.thread_id {
        return Err(rusqlite::Error::InvalidQuery);
    }
    // 幂等 / 冲突核对：同一源动作的既有 verified 记录，按**完整既存 scope** 比
    // 对（host + thread + 证据；source 由 WHERE 钉死）——任一不同都是不同核销
    // 事实：不得冒当成功，也不得覆写旧记录的 host/evidence/时间。
    let existing: Option<(String, String, String)> = tx
        .query_row(
            "SELECT host_id, thread_id, evidence_turn_id FROM codex_barrier_resolutions \
 WHERE source_action_id = ?1 AND reason = 'verified_complete'",
            [source_action_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((rec_host, rec_thread, rec_turn)) = existing {
        return if rec_host == scope.host_id
            && rec_thread == scope.thread_id
            && rec_turn == evidence_turn_id
        {
            Ok(true) // 同一已核销事实幂等成立：零写入（tx 丢弃即回滚，无副作用）
        } else {
            // scope / 证据冲突：不得覆写旧事实，也不得冒当成功
            Err(rusqlite::Error::InvalidQuery)
        };
    }
    if reserved_writer {
        // 等原 ACK 或显式核对落账，保留回显确认入口和原书本身份。
        return Ok(false);
    }
    if require_bound_send
        && !get_row(&tx, source_action_id)?.is_some_and(|row| {
            row.kind == "send"
                && row.state == ActionState::Accepted
                && row.route == ControlRoute::DesktopIpc
                && row.compat_outstanding
                && row.compat_turn_id.as_deref() == Some(evidence_turn_id)
                && row.receipt.is_some_and(|receipt| {
                    receipt.delivery == Delivery::Accepted
                        && receipt.turn_id.as_deref() == Some(evidence_turn_id)
                })
        })
    {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO codex_barrier_resolutions \
 (host_id, thread_id, source_action_id, reason, evidence_turn_id, target_action_id, \
 grant_attempt, resolved_at) VALUES (?1, ?2, ?3, 'verified_complete', ?4, NULL, NULL, ?5)",
        params![
            scope.host_id,
            scope.thread_id,
            source_action_id,
            evidence_turn_id,
            resolved_at
        ],
    )?;
    // 清源 fence 同事务：不动 state / receipt / barrier_force_released_at
    tx.execute(
        "UPDATE codex_actions SET compat_outstanding = 0 \
 WHERE action_id = ?1 AND thread_id = ?2",
        params![source_action_id, scope.thread_id],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Task4（2026-11-11 队列占位与强制插队 TDD）：读源动作的 `verified_complete`
/// 核销记录（host / thread / evidence_turn）——orphan book 对账的输入缝：内存
/// book 残留而源 fence 已被核销事务消化（提交后中断 / 旧版清理）时，按记录事实
/// 条件补清旧 book，不依赖 fence 在册、不重新推导另一证据覆写原记录。
/// `reason = 'verified_complete'` 钉死——**显式接管记录（explicit_takeover）绝不
/// 匹配**（仅对目标 attempt 生效，不是全局完成）。无记录 → `None`。
pub(crate) fn verified_complete_record_conn(
    conn: &Connection,
    source_action_id: &str,
) -> rusqlite::Result<Option<(String, String, String)>> {
    conn.query_row(
        "SELECT host_id, thread_id, evidence_turn_id FROM codex_barrier_resolutions \
 WHERE source_action_id = ?1 AND reason = 'verified_complete'",
        [source_action_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

/// Task5（2026-11-11 队列占位与强制插队 TDD）：多源显式强制插队接管——选中
/// queued 行独立越过历史 book/DB fence，无需证明旧源完成。
///
/// 源集合为 **0..N**（空切片合法）：空 = 本线程无历史限制，仍完成目标 reserve +
/// attempt 授权消费 + reserve 审计（各恰一次），只是 **0 条 explicit 记录**——
/// 不伪造 record（接管权只来自真实在册源）。重复源入参（如 `[a,b,a]`）由核心
/// 内部按**首次出现顺序**去重一次：⓪ 校验与 ③ explicit INSERT 使用同一独特源
/// 列表——既不得触发 UNIQUE 冲突，也不得以 INSERT OR IGNORE 吞掉真实 SQL 故障；
/// 「书签源优先」的相对顺序由调用方收集顺序保证，本层去重不重排。
///
/// 单事务语义（顺序即依赖）：
/// ⓪ 非空独特源逐个存在 + thread 归属核对（先于一切副作用：任一非法源——空串 /
///    不存在 / 跨 thread → `Err`，零部分 reserve/consume/record/audit 效果；
///    保留 Task2 原错误语义，不吞成 `false`）；
/// ① 目标 queued→reserved CAS（一次；thread 归属一致才可预约）；
/// ② 对应 attempt 的首次授权消费 CAS（一次；跨 action / 跨 thread / attempt
///    代际不符 / 已消费全部无效）；
/// ③ 逐独特源 explicit 记录（0..N 条；同源同目标同 attempt 唯一，冲突即失败——
///    第 N 源失败时事务整体回滚，先前源不留痕迹）；
/// ④ 审计起始行（一次；与 reserve 同事务，reserve 硬约束）。
///
/// `true` 仅本次取得新派发权；非法源 → `Err`；目标已离开 queued / 授权缺失或
/// 已消费 / **目标自身持有未解 compat fence**（`compat_outstanding = 1`——自己的
/// 屏障不是可越对象，Task6-self-fence）→ `Ok(false)`（事务回滚零效果——不得成为
/// 第二次派发许可；其他目标 / 下一 attempt 不能借用）。外部源（Queued/Unknown
/// 历史行）的 fence 不在本条件内——可越性由 explicit 记录让渡语义承载。
/// 不改源动作投递状态 / force 时间 / 队列暂停 / 其他 queue，不自动重发
/// Unknown/Accepted；源历史状态不硬等同真实 writer（后续上层验证）；
/// 不从本方法发送任何 Frame。
pub(crate) fn reserve_with_barrier_takeover_sources_conn(
    conn: &Connection,
    scope: &ThreadKey,
    source_action_ids: &[String],
    target_action_id: &str,
    grant_attempt: i64,
    route: ControlRoute,
    resolved_at: i64,
) -> rusqlite::Result<bool> {
    let unique_sources = dedupe_sources(source_action_ids);
    let tx = conn.unchecked_transaction()?;
    reserve_sources_validity_in_tx(&tx, scope, &unique_sources)?;
    // false = CAS 失败：不 commit（事务随后 drop 回滚 ② 一并撤销）——与升级前
    // 「return Ok(false) → tx drop 回滚」语义逐字一致。
    let resolved = reserve_with_barrier_takeover_in_tx(
        &tx,
        scope,
        &unique_sources,
        target_action_id,
        grant_attempt,
        route,
        resolved_at,
    )?;
    if resolved {
        tx.commit()?;
    }
    Ok(resolved)
}

/// Task7：源列表按首次出现顺序去重（纯计算，先于一切 DB 副作用）。
fn dedupe_sources(source_action_ids: &[String]) -> Vec<&str> {
    let mut unique_sources: Vec<&str> = Vec::with_capacity(source_action_ids.len());
    for source_action_id in source_action_ids {
        let id: &str = source_action_id.as_str();
        if !unique_sources.contains(&id) {
            unique_sources.push(id);
        }
    }
    unique_sources
}

/// Task7：⓪ 非空独特源逐个存在 + thread 归属核对（任一非法源 → Err 零部分
/// 效果；空集合合法——无历史限制，跳过）。
fn reserve_sources_validity_in_tx(
    tx: &Transaction,
    scope: &ThreadKey,
    unique_sources: &[&str],
) -> rusqlite::Result<()> {
    for source_action_id in unique_sources {
        let src_thread: Option<String> = tx
            .query_row(
                "SELECT thread_id FROM codex_actions WHERE action_id = ?1",
                [source_action_id],
                |r| r.get(0),
            )
            .optional()?;
        if src_thread.as_deref() != Some(scope.thread_id.as_str()) {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(())
}

/// Task7：② 目标 queued→reserved CAS → ③ 授权消费 CAS → ④ 逐源 explicit →
/// ⑤ reserve 审计（SQL 主体，事务内复用）。`false` = CAS 失败：**调用方不得
/// commit**（事务 drop 回滚全部效果——与升级前逐字一致）。
fn reserve_with_barrier_takeover_in_tx(
    tx: &Transaction,
    scope: &ThreadKey,
    unique_sources: &[&str],
    target_action_id: &str,
    grant_attempt: i64,
    route: ControlRoute,
    resolved_at: i64,
) -> rusqlite::Result<bool> {
    // ② 目标 queued→reserved CAS（一次，含 thread 归属）。Task6-self-fence（review
    // 720 确认回归）：并入 `compat_outstanding = 0`——**目标自身**的未解屏障不是
    // 任何源集合（空/含自身/仅外部）可越过的对象；条件与预约同语句 = 读查后
    // race 的权威兜底（不先读后写）。命中时回滚零效果：grant 不消费、无 explicit、
    // 无审计、claim/源行原样。
    let n = tx.execute(
        "UPDATE codex_actions SET state = 'reserved', route = ?2, queued_text = NULL, \
 frozen_text = queued_text, frozen_signature_applied = signature_applied, \
 updated_at = ?3 WHERE action_id = ?1 AND thread_id = ?4 AND state = 'queued' \
 AND compat_outstanding = 0",
        params![
            target_action_id,
            route_to_str(route),
            resolved_at,
            scope.thread_id
        ],
    )?;
    if n == 0 {
        return Ok(false); // 重复 / 已离开 queued / 目标自身 fence 在场：回滚零效果，不再许可派发
    }
    // ③ 对应 attempt 的首次授权消费 CAS（一次）
    let n = tx.execute(
        "UPDATE codex_bypass_grant SET consumed_at = ?4 \
 WHERE action_id = ?1 AND thread_id = ?2 AND attempt = ?3 AND consumed_at IS NULL",
        params![
            target_action_id,
            scope.thread_id,
            grant_attempt,
            resolved_at
        ],
    )?;
    if n == 0 {
        return Ok(false); // 授权缺失 / 已消费 / attempt 代际不符：回滚（② 一并撤销）
    }
    // ④ 逐独特源 explicit 记录（0..N；同源同目标同 attempt 唯一，冲突即失败——
    // 与 ⓪ 校验同一独特源列表，重复入参不产生重复 INSERT）
    for source_action_id in unique_sources {
        tx.execute(
            "INSERT INTO codex_barrier_resolutions \
 (host_id, thread_id, source_action_id, reason, evidence_turn_id, target_action_id, \
 grant_attempt, resolved_at) VALUES (?1, ?2, ?3, 'explicit_takeover', NULL, ?4, ?5, ?6)",
            params![
                scope.host_id,
                scope.thread_id,
                source_action_id,
                target_action_id,
                grant_attempt,
                resolved_at
            ],
        )?;
    }
    // ⑤ 审计起始行与 reserve 同事务（reserve 硬约束）
    let Some(row) = get_row(tx, target_action_id)? else {
        return Ok(false);
    };
    super::write_audit::record_conn_checked(
        tx,
        resolved_at,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "codex_desktop_ipc",
        audit_action_of(&row.kind),
        &audit_summary(&row),
        "reserved",
    )?;
    Ok(true)
}

/// Task7：reserve 的 checked 变体——取得连接锁 + `BEGIN IMMEDIATE` 等写事务资格、
/// 完成全部源只读合法性校验后、首条业务 UPDATE 前执行 `authorize`（最终闸；
/// `None` = 意图已换代/到期 → `StaleIntent`，回滚零业务 mutation）。authorize
/// 返回的时间戳只作本事务 reserve/consume/explicit/audit 时间，不作期限判据。
/// 旧入口 [`reserve_with_barrier_takeover_sources_conn`] 语义/签名不变。
pub(crate) fn reserve_with_barrier_takeover_sources_checked_conn(
    conn: &Connection,
    scope: &ThreadKey,
    source_action_ids: &[String],
    target_action_id: &str,
    grant_attempt: i64,
    route: ControlRoute,
    authorize: impl FnOnce() -> Option<i64>,
) -> rusqlite::Result<CheckedMutation<bool>> {
    let unique_sources = dedupe_sources(source_action_ids);
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    reserve_sources_validity_in_tx(&tx, scope, &unique_sources)?;
    let Some(resolved_at) = authorize() else {
        return Ok(CheckedMutation::StaleIntent);
    };
    let resolved = reserve_with_barrier_takeover_in_tx(
        &tx,
        scope,
        &unique_sources,
        target_action_id,
        grant_attempt,
        route,
        resolved_at,
    )?;
    if resolved {
        tx.commit()?;
    }
    Ok(CheckedMutation::Applied(resolved))
}

/// 显式强制插队接管（Task2 单源 API，语义逐字不变）：多源实现的单元素切片
/// 包装——预约目标动作 + 消费对应 attempt 的首次授权 + 登记
/// explicit 事实（evidence 为空——不伪造完成证据），**同一事务**。
///
/// 单事务语义（顺序即依赖）：
/// ⓪ 源存在 + thread 归属核对（先于一切副作用：非法源不得留下任何部分
///    reserve/consume/record/audit 效果）；
/// ① 目标 queued→reserved CAS（thread 归属一致才可预约）；
/// ② 对应 attempt 的首次授权消费 CAS（跨 action / 跨 thread / attempt 代际不符 /
///    已消费全部无效）；
/// ③ 源→目标 attempt 的 explicit 记录（同源同目标同 attempt 唯一）；
/// ④ 审计起始行（reserve 硬约束：CAS 与审计同事务）。
///
/// `true` 仅本次取得新派发权；源不存在 / 归属他 thread → `Err`；目标已离开
/// queued / 授权缺失或已消费 → `Ok(false)`（事务回滚零效果——不得成为第二次
/// 派发许可；其他目标 / 下一 attempt 不能借用）。
/// 不改源动作投递状态 / force 时间 / 队列暂停 / 其他 queue，不自动重发
/// Unknown/Accepted；源历史状态不硬等同真实 writer（后续上层验证）；
/// 不从本方法发送任何 Frame。
pub(crate) fn reserve_with_barrier_takeover_conn(
    conn: &Connection,
    scope: &ThreadKey,
    source_action_id: &str,
    target_action_id: &str,
    grant_attempt: i64,
    route: ControlRoute,
    resolved_at: i64,
) -> rusqlite::Result<bool> {
    let sources = [source_action_id.to_string()];
    reserve_with_barrier_takeover_sources_conn(
        conn,
        scope,
        &sources,
        target_action_id,
        grant_attempt,
        route,
        resolved_at,
    )
}

/// 撤回：CAS queued→cancelled（仅属主设备），保留 actionId 墓碑、清正文并审计。
/// reserved/accepted/unknown 不可撤（返回 false）。
pub(crate) fn retract_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let n = tx.execute(
        "UPDATE codex_actions SET state = 'cancelled', queued_text = NULL, \
 frozen_text = NULL, frozen_signature_applied = NULL, \
 zero_write_at = NULL, zero_write_reason = NULL, updated_at = ?3 \
 WHERE action_id = ?1 AND device_id = ?2 AND state = 'queued'",
        params![action_id, device_id, now_ms],
    )?;
    if n == 0 {
        return Ok(false);
    }
    let Some(row) = get_row(&tx, action_id)? else {
        return Ok(false);
    };
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "codex_desktop_ipc",
        "retract",
        &audit_summary(&row),
        "cancelled",
    )?;
    tx.commit()?;
    Ok(true)
}

// =====================================================
// PR #117 兼容 fence
// =====================================================
/// 置 fence（bridge 在 compat 发送前调用：持久 reserved + fence）。
/// `barrier_force_released_at IS NULL` 守卫（2026-10-19）：人工解除过的行不回置
/// 屏障（单调性——解除后任何路径不得再置 1）；verified 核销在册的源动作同守卫
/// （Task2：屏障已随核销消化，不得复活）。
pub(crate) fn set_compat_fence_conn(
    conn: &Connection,
    action_id: &str,
    message_id: Option<&str>,
    turn_id: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let sql = format!(
        "UPDATE codex_actions SET compat_outstanding = 1, compat_message_id = ?2, \
 compat_turn_id = ?3, updated_at = ?4 \
 WHERE action_id = ?1 AND barrier_force_released_at IS NULL AND NOT {resolved} AND {eligible}",
        resolved = VERIFIED_RESOLVED_PREDICATE,
        eligible = TURN_FENCE_ELIGIBLE
    );
    conn.execute(&sql, params![action_id, message_id, turn_id, now_ms])?;
    Ok(())
}

/// 置 fence 只读核对证据（rollout 基线 + 已组装文本 hash；随 fence 持久保存）
pub(crate) fn set_compat_evidence_conn(
    conn: &Connection,
    action_id: &str,
    rollout_path: Option<&str>,
    rollout_baseline: Option<u64>,
    wire_hash: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE codex_actions SET compat_rollout_path = ?2, compat_rollout_baseline = ?3, \
 compat_wire_hash = ?4, updated_at = ?5 \
 WHERE action_id = ?1",
        params![
            action_id,
            rollout_path,
            rollout_baseline.map(|v| v as i64),
            wire_hash,
            now_ms
        ],
    )?;
    Ok(())
}

/// P2（2026-10-30）：**native 保守屏障**的核对证据补录——只补 `compat_wire_hash`
/// （本次写出的已组装文本 hash），且仅在尚未登记时写入（幂等，绝不覆盖/伪造
/// compat bridge 的 rollout 证据）。供 settle 路径的 native Unknown 屏障只读核对。
pub(crate) fn set_native_wire_evidence_conn(
    conn: &Connection,
    action_id: &str,
    wire_hash: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE codex_actions SET compat_wire_hash = ?2, updated_at = ?3 \
 WHERE action_id = ?1 AND compat_wire_hash IS NULL",
        params![action_id, wire_hash, now_ms],
    )?;
    Ok(())
}

/// 该 Thread 是否有未清 fence（fence 在册 = 队列不接力，界面说明需回 Desktop 核对）
pub(crate) fn has_uia_fence_conn(conn: &Connection, thread_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codex_actions WHERE thread_id = ?1 AND route = 'desktop_uia'
         AND compat_outstanding = 1 AND barrier_force_released_at IS NULL)",
        [thread_id],
        |row| row.get(0),
    )
}

/// 该 Thread 是否有未决原生队列动作（T2-3 跨通道 fence）。
///
/// 与 [`has_uia_fence_conn`] 同判据（`compat_outstanding=1` 且未被人工强制释放）：
/// 原生队列动作在册时，IPC 队列不得接力新工作（`register_signed` 落 `not_sent`），
/// 避免跨通道重复投递。`replied_completed` 会清 `compat_outstanding`，fence 随之消失。
pub(crate) fn has_native_queue_fence_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codex_actions WHERE thread_id = ?1 \
         AND route = 'desktop_native_queue' \
         AND compat_outstanding = 1 AND barrier_force_released_at IS NULL)",
        [thread_id],
        |row| row.get(0),
    )
}

pub(crate) fn has_compat_fence_conn(conn: &Connection, thread_id: &str) -> rusqlite::Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM codex_actions WHERE thread_id = ?1 AND compat_outstanding = 1",
        [thread_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// 在册 fence 摘要（2026-10-18 形态适配配套；复审 P2-3 三态化）：(route, state,
/// 绑定 turnId 非空)。原生 Accepted 动作的 Turn 屏障与兼容路径 fence 共用
/// compat_outstanding 槽位，但阻塞语义不同——Unknown/缺 turnId 的保守屏障
/// **没有自动恢复路径**，不得与「等待 Turn 完成」同文案。空集 = 无在册 fence。
pub(crate) fn outstanding_fence_summary_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<(String, String, bool)>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT route, state, (compat_turn_id IS NOT NULL) FROM codex_actions \
 WHERE thread_id = ?1 AND compat_outstanding = 1",
    )?;
    let rows = stmt.query_map([thread_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? != 0,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// 在册**原生**屏障绑定的 turnId（2026-10-21 打断端点用）：route=desktop_ipc 且
/// state=accepted 且 compat_outstanding=1 且 compat_turn_id 非空。取 seq 最大的一条
/// （最新派发的那个回合）——打断端点用它作 `expectedTurnId` 安全阀：Desktop 侧
/// 「与当前活动回合不符 → 静默不动作」，避免打断到别的回合。
/// 无在册原生屏障 → None（调用方据此决定是否传 expectedTurnId）。
pub(crate) fn outstanding_native_turn_id_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Option<String>> {
    let mut stmt = conn.prepare(
        "SELECT compat_turn_id FROM codex_actions \
 WHERE thread_id = ?1 AND route = 'desktop_ipc' AND state = 'accepted' \
 AND compat_outstanding = 1 AND compat_turn_id IS NOT NULL \
 ORDER BY seq DESC LIMIT 1",
    )?;
    let mut rows = stmt.query([thread_id])?;
    match rows.next()? {
        Some(r) => Ok(Some(r.get::<_, String>(0)?)),
        None => Ok(None),
    }
}

/// **原子** compat 派发屏障（R9.1，2026-10-17 审计）：fence 与只读核对证据在**同一条
/// UPDATE** 内持久化（单语句原子性）——持久化成功是 compat bridge 调用真实 helper 的
/// 前提；写失败时 helper 不被调用，动作如实落账。
/// `barrier_force_released_at IS NULL` 守卫（2026-10-19）：人工解除过的行不回置屏障；
/// verified 核销在册的源动作同守卫（Task2：屏障已随核销消化，不得复活）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_compat_dispatch_barrier_conn(
    conn: &Connection,
    action_id: &str,
    message_id: Option<&str>,
    turn_id: Option<&str>,
    rollout_path: Option<&str>,
    rollout_baseline: Option<u64>,
    wire_hash: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let sql = format!(
        "UPDATE codex_actions SET compat_outstanding = 1, compat_message_id = ?2, \
 compat_turn_id = ?3, compat_rollout_path = ?4, compat_rollout_baseline = ?5, \
 compat_wire_hash = ?6, updated_at = ?7 \
 WHERE action_id = ?1 AND barrier_force_released_at IS NULL AND NOT {resolved} AND {eligible}",
        resolved = VERIFIED_RESOLVED_PREDICATE,
        eligible = TURN_FENCE_ELIGIBLE
    );
    conn.execute(
        &sql,
        params![
            action_id,
            message_id,
            turn_id,
            rollout_path,
            rollout_baseline.map(|v| v as i64),
            wire_hash,
            now_ms
        ],
    )?;
    Ok(())
}

/// 有待发工作的 thread（hub 启动恢复 / 周期对账的枚举输入，R7.1/R7.2）：
/// 有 queued 普通消息 **或** 未清 compat 屏障（含 R6.3 的 Turn 顺序绑定）的 thread。
/// 空集合 = 单条 EXISTS 查询，零额外开销。
///
/// 性能（PR #165 复审 Important）：原 OR 形态谓词 planner 不认 partial index
///（实测 EXPLAIN 仍 `SCAN codex_actions` 全表）——改写为两个 partial index 子查询的
/// UNION（UNION 自带去重 ≡ 原 DISTINCT；ORDER BY 对并集生效，语义等价，等价性回归
/// 见 pending_work_union_equivalent_to_legacy_or）。每分支各自走
/// idx_codex_actions_compat_outstanding / idx_codex_actions_queued_send 的 partial
/// index 扫描（只触关心的行）。
const SQL_PENDING_WORK: &str = "SELECT thread_id FROM codex_actions WHERE compat_outstanding = 1 \
 UNION \
 SELECT thread_id FROM codex_actions WHERE state = 'queued' AND kind = 'send' \
 ORDER BY thread_id ASC";

pub(crate) fn threads_with_pending_work_conn(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(SQL_PENDING_WORK)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

/// 某 thread 是否有待发工作（引用计数挤出保护，R7.3：有 queued 待发/在册屏障的
/// thread 永不被 unfollow 挤出）。
pub(crate) fn thread_has_pending_work_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM codex_actions WHERE thread_id = ?1 \
 AND (compat_outstanding = 1 OR (state = 'queued' AND kind = 'send'))",
        [thread_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// R6.3 + 2026-10-17 复审 C1：Turn 顺序绑定行（重启后路由器内存重建的输入）：A 路
///（desktop_ipc）已落终态且**保守屏障在册**的动作——`compat_outstanding = 1 ∧
/// route='desktop_ipc' ∧ state IN ('accepted','unknown')`。`compat_turn_id` 复用为
/// 本次 Turn 身份的持久槽位（计划允许复用该列）；None = 保守屏障（unknown/缺
/// turnId——重启后同样保留限制，保守不释放）。
/// 谓词常量：与 idx_codex_actions_turn_binding partial index 同源（EXPLAIN 回归测试
/// 用同一文本，防谓词与索引漂移）。
const TURN_BINDING_PREDICATE: &str = "compat_outstanding = 1 AND route = 'desktop_ipc' \
     AND state IN ('accepted', 'unknown')";

/// 真实查询文本（COLS 全列投影）：`turn_binding_rows_conn` 与 EXPLAIN 回归测试共用
/// 同一份文本——终审 Minor：测试若钉简化投影，列集变化导致真实计划漂移时测试不红。
fn turn_binding_sql() -> String {
    format!(
        "SELECT {COLS} FROM codex_actions \
 WHERE {TURN_BINDING_PREDICATE} \
 ORDER BY seq ASC"
    )
}

pub(crate) fn turn_binding_rows_conn(conn: &Connection) -> rusqlite::Result<Vec<ActionRow>> {
    let sql = turn_binding_sql();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_action)?;
    rows.collect()
}

/// 读取该 Thread 全部在册 fence（seq 序；reconcile 只读核对的输入）
pub(crate) fn compat_fences_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<CompatFence>> {
    let sql = format!(
        "SELECT {COLS} FROM codex_actions WHERE thread_id = ?1 AND compat_outstanding = 1 \
 ORDER BY seq ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([thread_id], row_action)?;
    let mut out = Vec::new();
    for row in rows {
        let r = row?;
        if r.compat_outstanding {
            out.push(CompatFence {
                action_id: r.action_id,
                queued_message_id: r.compat_message_id,
                turn_id: r.compat_turn_id,
                rollout_path: r.compat_rollout_path,
                rollout_baseline: r.compat_rollout_baseline,
                wire_hash: r.compat_wire_hash,
            });
        }
    }
    Ok(out)
}

/// Task6-self-fence：读单个动作的在册 fence 标志（接管 Lost 后的复读分类用）。
/// 行不在 → 保守 `true`：该查询只被「快照仍 Queued」之后调用，行不在属并发撤回
/// 窄窗，按屏障在场的如实方向处理，不冒充任何业务原因。
pub(crate) fn compat_outstanding_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<bool> {
    let flag: Option<bool> = conn
        .query_row(
            "SELECT compat_outstanding FROM codex_actions WHERE action_id = ?1",
            [action_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(flag.unwrap_or(true))
}

/// 清除由唯一同文证明的未绑定屏障，保留取证后由其他入口改变的屏障。
pub(crate) fn clear_unbound_native_send_fence_conn(
    conn: &Connection,
    key: &ThreadKey,
    fence: &CompatFence,
    observed_state: ActionState,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE codex_actions SET compat_outstanding = 0, compat_message_id = NULL, \
         compat_turn_id = NULL, compat_rollout_path = NULL, compat_rollout_baseline = NULL, \
         compat_wire_hash = NULL, updated_at = ?1 \
         WHERE action_id = ?2 AND thread_id = ?3 AND kind = 'send' AND route = 'desktop_ipc' \
         AND compat_outstanding = 1 AND compat_turn_id IS NULL AND state = ?4 AND state NOT IN ('queued', 'reserved') \
         AND compat_wire_hash = ?5 AND compat_message_id IS ?6 \
         AND compat_rollout_path IS ?7 AND compat_rollout_baseline IS ?8",
        params![
            now_ms,
            fence.action_id,
            key.thread_id,
            state_to_str(observed_state),
            fence.wire_hash,
            fence.queued_message_id,
            fence.rollout_path,
            fence.rollout_baseline.map(|baseline| baseline as i64),
        ],
    )?;
    Ok(changed > 0)
}

/// 清 fence：**仅终态动作允许**（queued/reserved → false，上层映射 Conflict）——
/// Accepted/Unknown 必须先经只读核对（Task 8 reconcile）拿到 Turn 完成证据；helper
/// 「已消费」回执不算证据。无行 = 幂等清除（true）。
pub(crate) fn clear_compat_fence_conn(
    conn: &Connection,
    action_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let Some(row) = get_row(conn, action_id)? else {
        return Ok(true); // 无行 = 幂等清除
    };
    if matches!(row.state, ActionState::Queued | ActionState::Reserved) {
        return Ok(false);
    }
    conn.execute(
        "UPDATE codex_actions SET compat_outstanding = 0, compat_message_id = NULL, \
 compat_turn_id = NULL, compat_rollout_path = NULL, \
 compat_rollout_baseline = NULL, compat_wire_hash = NULL, updated_at = ?2 \
 WHERE action_id = ?1",
        params![action_id, now_ms],
    )?;
    Ok(true)
}

// =====================================================
// 人工解除屏障（2026-10-19 无出口屏障修复，PR #165 复审 Important）
// =====================================================
/// [`force_release_barrier_conn`] 的结果（内部类型；HTTP 映射在 remote::codex_ipc）。
#[derive(Debug)]
pub(crate) enum ForceReleaseRow {
    /// 不存在 / 非属主设备（HTTP 404——不给存在性预言机）
    NotFound,
    /// 本次 CAS 解除成功（解除后的行；同事务已写审计）
    Released(ActionRow),
    /// 幂等命中：此前已人工解除过（返回当前行；零新写入零审计）
    AlreadyReleased(ActionRow),
    /// 屏障不在册（queued 应走既有撤回 / 屏障已被自动路径解除 / 从未在册）→ HTTP 409
    NotEligible(ActionRow),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForceReleaseScope {
    Legacy {
        reject_ordinary_nq_accepted_unbound: bool,
    },
    #[cfg(all(any(windows, target_os = "macos"), feature = "codex-native-queue-core"))]
    OrdinaryNqAcceptedUnbound,
}

/// 人工解除保守屏障（复审 Important：native 投递 unknown 的队列屏障无出口）：
/// **原子 CAS UPDATE**——仅属主设备、仅「屏障在册且已终态」的行（state IN
/// ('unknown','accepted')；queued 走既有撤回，reserved 在飞行有自动路径不在此列），
/// 同事务写审计；重复调用幂等（已解除过的行返回 [`ForceReleaseRow::AlreadyReleased`]，
/// 绝不重复写审计）。解除同时落 `barrier_force_released_at` 标记——全部置屏障写点
/// 带同名单调性守卫，解除后任何路径不得把 `compat_outstanding` 置回 1。
#[cfg(test)]
pub(crate) fn force_release_barrier_conn(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    now_ms: i64,
) -> rusqlite::Result<ForceReleaseRow> {
    force_release_barrier_checked_conn(
        conn,
        action_id,
        device_id,
        now_ms,
        ForceReleaseScope::Legacy {
            reject_ordinary_nq_accepted_unbound: false,
        },
        |commit| Ok::<_, rusqlite::Error>(commit()),
    )?
}

/// 原子 CAS 解除保守屏障，并在 `tx.commit()` 前通过调用方同步点回调完成最后核验与提交。
///
/// 若 `commit_gate` 未调用或返回 `Err(e)`，事务随 `drop(tx)` 自动回滚（零持久写入、零审计行）。
pub(crate) fn force_release_barrier_checked_conn<E, F>(
    conn: &Connection,
    action_id: &str,
    device_id: &str,
    now_ms: i64,
    scope: ForceReleaseScope,
    commit_gate: F,
) -> rusqlite::Result<Result<ForceReleaseRow, E>>
where
    F: FnOnce(Box<dyn FnOnce() -> rusqlite::Result<()> + '_>) -> Result<rusqlite::Result<()>, E>,
{
    let Some(row) = get_row(conn, action_id)? else {
        return Ok(Ok(ForceReleaseRow::NotFound));
    };
    if row.device_id != device_id {
        return Ok(Ok(ForceReleaseRow::NotFound));
    }
    if row.route == ControlRoute::DesktopUia {
        return Ok(Ok(ForceReleaseRow::NotEligible(row)));
    }
    if row.barrier_force_released_at.is_some() {
        return Ok(Ok(ForceReleaseRow::AlreadyReleased(row)));
    }
    let is_nq_accepted_unbound = row.route == ControlRoute::DesktopNativeQueue
        && row.state == ActionState::Accepted
        && row.compat_turn_id.is_none();
    match scope {
        #[cfg(all(any(windows, target_os = "macos"), feature = "codex-native-queue-core"))]
        ForceReleaseScope::OrdinaryNqAcceptedUnbound => {
            if !is_nq_accepted_unbound || !row.compat_outstanding {
                return Ok(Ok(ForceReleaseRow::NotEligible(row)));
            }
        }
        ForceReleaseScope::Legacy {
            reject_ordinary_nq_accepted_unbound: true,
        } => {
            if is_nq_accepted_unbound {
                return Ok(Ok(ForceReleaseRow::NotEligible(row)));
            }
        }
        ForceReleaseScope::Legacy {
            reject_ordinary_nq_accepted_unbound: false,
        } => {}
    }
    let tx = conn.unchecked_transaction()?;
    let n = match scope {
        #[cfg(all(any(windows, target_os = "macos"), feature = "codex-native-queue-core"))]
        ForceReleaseScope::OrdinaryNqAcceptedUnbound => tx.execute(
            "UPDATE codex_actions SET compat_outstanding = 0, compat_message_id = NULL, \
 compat_turn_id = NULL, compat_rollout_path = NULL, \
 compat_rollout_baseline = NULL, compat_wire_hash = NULL, \
 barrier_force_released_at = ?3, updated_at = ?3 \
 WHERE action_id = ?1 AND device_id = ?2 AND compat_outstanding = 1 \
 AND route = 'desktop_native_queue' AND state = 'accepted' \
 AND compat_turn_id IS NULL \
 AND barrier_force_released_at IS NULL",
            params![action_id, device_id, now_ms],
        )?,
        ForceReleaseScope::Legacy {
            reject_ordinary_nq_accepted_unbound: true,
        } => tx.execute(
            "UPDATE codex_actions SET compat_outstanding = 0, compat_message_id = NULL, \
 compat_turn_id = NULL, compat_rollout_path = NULL, \
 compat_rollout_baseline = NULL, compat_wire_hash = NULL, \
 barrier_force_released_at = ?3, updated_at = ?3 \
 WHERE action_id = ?1 AND device_id = ?2 AND compat_outstanding = 1 \
 AND state IN ('unknown', 'accepted') \
 AND NOT (route = 'desktop_native_queue' AND state = 'accepted' \
          AND compat_turn_id IS NULL) \
 AND barrier_force_released_at IS NULL",
            params![action_id, device_id, now_ms],
        )?,
        ForceReleaseScope::Legacy {
            reject_ordinary_nq_accepted_unbound: false,
        } => tx.execute(
            "UPDATE codex_actions SET compat_outstanding = 0, compat_message_id = NULL, \
 compat_turn_id = NULL, compat_rollout_path = NULL, \
 compat_rollout_baseline = NULL, compat_wire_hash = NULL, \
 barrier_force_released_at = ?3, updated_at = ?3 \
 WHERE action_id = ?1 AND device_id = ?2 AND compat_outstanding = 1 \
 AND state IN ('unknown', 'accepted') \
 AND barrier_force_released_at IS NULL",
            params![action_id, device_id, now_ms],
        )?,
    };
    if n == 0 {
        // CAS 未命中：屏障不在册（queued / reserved 在飞 / 已被自动路径解除）。
        // 事务零写入，直接丢弃；返回当前行供上层区分 409 文案。
        drop(tx);
        let cur = get_row(conn, action_id)?.unwrap_or(row);
        return Ok(Ok(ForceReleaseRow::NotEligible(cur)));
    }
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        &row.device_id,
        &row.device_name,
        "codex",
        &row.thread_id,
        "codex_desktop_ipc",
        "force_continue",
        &audit_summary(&row),
        "barrier_force_released",
    )?;
    // 用 Option 持有未提交事务，仅当同步点回调真正放行并调用 commit 时才提交。
    let tx_slot = std::cell::RefCell::new(Some(tx));
    let commit_result = commit_gate(Box::new(|| {
        if let Some(tx) = tx_slot.borrow_mut().take() {
            tx.commit()
        } else {
            Ok(())
        }
    }));
    match commit_result {
        Ok(Ok(())) => {
            // 若调用方返回 Ok 但漏调 commit 闭包，显式回滚并按未解除处理。
            if let Some(uncommitted) = tx_slot.into_inner() {
                drop(uncommitted);
                let cur = get_row(conn, action_id)?.unwrap_or(row);
                return Ok(Ok(ForceReleaseRow::NotEligible(cur)));
            }
            let released = get_row(conn, action_id)?.unwrap_or(row);
            Ok(Ok(ForceReleaseRow::Released(released)))
        }
        Ok(Err(db_err)) => {
            drop(tx_slot.into_inner());
            Err(db_err)
        }
        Err(gate_err) => {
            drop(tx_slot.into_inner());
            Ok(Err(gate_err))
        }
    }
}

/// D24（2026-11-26 复审裁决）：自动接力的**未决未知闸**——本 Thread 是否存在
/// 「普通发送的 unknown、无回合身份、保守屏障在册且未经人工解除」的行。
///
/// 该形态是 `turn_bindings`（P6）主动过滤掉的：无 turn 身份的 unknown 不能被
/// 重建为「在飞回合」，否则线程会被**永久**冻结（连新消息也发不出去）。但 D24
/// 要求「未知不得继续自动发送」——因此自动接力必须单独查这一读者，停在队首
/// 之前；手动发送/插队与其它 Thread 不走本闸（P6/P11 liveness 保留）。
/// 用户经既有 force-continue（`force_release_barrier_conn`）清屏障后本闸解除。
pub(crate) fn unresolved_unknown_without_turn_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codex_actions \
 WHERE thread_id = ?1 AND kind = 'send' AND route = 'desktop_ipc' \
 AND state = 'unknown' AND COALESCE(compat_outstanding, 0) = 1 \
 AND (compat_turn_id IS NULL OR compat_turn_id = '') \
 AND barrier_force_released_at IS NULL)",
        [thread_id],
        |r| r.get(0),
    )
}

/// 该 Thread 全部在册屏障的 action_id（seq 序；队列视图 `blockedActionIds`——
/// 人工解除端点的靶向清单，前端按钮据此逐个解除）。
///
/// PR #165 复审（Minor）：仅列**人工可解除**的行——`state IN ('unknown','accepted')`
/// 与 [`force_release_barrier_conn`] 的 CAS 谓词一致。reserved 在飞行（compat
/// 兜底在飞 fence）虽有 compat_outstanding=1，但有自动落账路径且端点会 409，
/// 不进清单（否则前端「继续队列」按钮必踩 409）。
pub(crate) fn barrier_action_ids_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT action_id FROM codex_actions \
 WHERE thread_id = ?1 AND compat_outstanding = 1 \
 AND state IN ('unknown', 'accepted') \
 AND route <> 'desktop_uia' \n  ORDER BY seq ASC",
    )?;
    let rows = stmt.query_map([thread_id], |r| r.get::<_, String>(0))?;
    rows.collect()
}

// =====================================================
// S4：人工继续（撤销写出权 + 解除屏障 + 唯一后继，单事务）与补绑
// =====================================================
/// 复审 round 4（V2）：收尾落 Unknown 时**演进 claim**（清 `claimed_at`，行保留）。
///
/// 语义：claim 的含义是「首次写出权已被 writer 取得、尝试在途」——而 Unknown 收尾
/// 意味着该次尝试**已经结束**（结果未知）：writer 不再存在，claim 的保护目的（阻止
/// 人工继续撤销在途写出权造成双投）随之终结。不清除的后果：人工继续的撤销 CAS
/// `WHERE claimed_at IS NULL` 永远 0 行 → 知情新发出口被已收尾的旧尝试永久堵死
///（设计 §6.2「明确接受知情重复风险」的主要使用场景被删除）。行保留 +
/// `has_write_revoke_conn` 只认 `revoked_at` —— 写边界检查与撤销单调性不受影响。
/// 不变量：`claimed_at IS NOT NULL` ⇒ 动作可能仍在派发在途。
pub(crate) fn clear_write_claim_conn(conn: &Connection, action_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE codex_write_revoke SET claimed_at = NULL WHERE action_id = ?1",
        params![action_id],
    )?;
    Ok(())
}

/// 读动作的归属 thread 与正式消息身份（S4 核对/人工继续/迟到回执身份校验的输入；
/// 经 `DeviceStore::with` 直查——AdapterDispatch 持有的是 DeviceStore 而非 ActionStore）。
pub(crate) fn action_thread_and_cmid_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<(String, String)>> {
    conn.query_row(
        "SELECT thread_id, client_message_id FROM codex_actions WHERE action_id = ?1",
        [action_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    )
    .optional()
}

/// 读派发权撤销标记（写出边界检查用：旧派发任务在真正 start-turn 之前必查）。
/// 复审 R-T1 两态行：**只认撤销态**（revoked_at 非 NULL）——claim-only 行（写右
/// 已取得、未撤销）不算撤销（否则已越过不可撤回写入点的动作会被误拦收尾）。
pub(crate) fn has_write_revoke_conn(conn: &Connection, action_id: &str) -> rusqlite::Result<bool> {
    // 测试缝：慢读期间由钩子模拟撤权（钩子在冻结事务内运行，不能另开写连接自锁）。
    // 生产构建恒不读取；用例结束由 reset_delivery_test_state 复位。
    #[cfg(all(test, windows))]
    if crate::database::dao::codex_actions::TEST_WRITE_REVOKE_OVERRIDE
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        return Ok(true);
    }
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM codex_write_revoke \
 WHERE action_id = ?1 AND revoked_at IS NOT NULL",
        [action_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// 慢读期间撤权的测试覆盖开关（仅 Windows 测试构建；生产不可达）。
#[cfg(all(test, windows))]
pub(crate) static TEST_WRITE_REVOKE_OVERRIDE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(all(test, windows))]
pub(crate) fn install_test_write_revoke_override(value: bool) {
    TEST_WRITE_REVOKE_OVERRIDE.store(value, std::sync::atomic::Ordering::SeqCst);
}

/// 复审 R-T1：**取得首次写出权**（writer 在真正 `write_all` 前调用的原子 CAS——
/// 「取得首次写出权」的线性化点）。单条 UPSERT+WHERE：
/// * 无行 → 插入 claim 行（true）；
/// * 有行且未撤销（含此前 claim 重试）→ 刷新 claimed_at（true，幂等重取——
///   busy 回队后的再派发合法）；
/// * 有行且已撤销 → 0 行（false，撤销胜出 → 调用方零首次写出）。
///
/// 与人工继续事务的撤销 CAS 竞争**同一行同一状态**：SQLite 写串行化保证两个
/// 单语句恰好一先一后全有或全无（无中间窗口）。
pub(crate) fn claim_write_right_conn(
    conn: &Connection,
    action_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "INSERT INTO codex_write_revoke (action_id, claimed_at) \
 SELECT ?1, ?2 WHERE NOT EXISTS (\
   SELECT 1 FROM codex_actions AS own JOIN codex_actions AS ax ON ax.thread_id = own.thread_id \
   WHERE own.action_id = ?1 AND ax.action_id <> own.action_id AND ax.route IN ('desktop_ax', 'desktop_uia', 'desktop_native_queue') \
   AND ax.compat_outstanding = 1 AND ax.barrier_force_released_at IS NULL\
 ) ON CONFLICT(action_id) DO UPDATE SET claimed_at = excluded.claimed_at \
 WHERE revoked_at IS NULL",
        params![action_id, now_ms],
    )?;
    Ok(n > 0)
}

/// [`manual_resume_conn`] 的结果（内部形态；服务层映射见 `ActionStore::manual_resume`）。
#[derive(Debug)]
pub(crate) enum ManualResumeDao {
    /// 不存在（HTTP 404）。
    NotFound,
    /// 确认期间已收敛（accepted/rejected/cancelled）→ 返回当前行，零写入。
    Converged(ActionRow),
    /// 后继已存在（幂等重放 / 并发输家）→ 返回原动作行 + 既有后继 id。
    AlreadyResumed(ActionRow, String),
    /// 复审 R-T1：写右已被 writer 取得（claim 先于撤销）——撤销 CAS 0 行，
    /// **不建后继、零写入**。复审 round 4 V2 语义收窄：claim 的保护范围 = 派发
    /// **在途**（收尾落 Unknown 时 claim 已被清除/演进）——本结果只表达「尝试
    /// 仍在进行」，HTTP 面映射独立状态 `write_right_in_flight`（不是 converged）；
    /// 收尾后的人工继续不受 claim 阻挡（设计 §6.2 知情新发出口）。
    WriteRightObtained(ActionRow),
    /// 本次成功（原动作行已定格、撤销/解除/后继登记同一事务内完成）。
    Resumed(ActionRow, String),
    /// queued → 走既有撤回（HTTP 409）。
    Queued(ActionRow),
    /// 正文与原动作 payload 不符（同 ID 异载荷拒绝；HTTP 409）。
    TextMismatch(ActionRow),
    /// 后继 actionId 与既有行载荷冲突（同事务回滚；HTTP 409 action_conflict）。
    Conflict,
}

/// S4 人工继续**单事务**（设计 §6.2「一致完成」；裁决 #3「同一持久事务内完成，
/// 中间态不可见」）：在同一 SQLite 事务内依次完成——
/// ① 复核当前状态（accepted/rejected/cancelled → Converged 零写入；queued → Queued）；
/// ② 正文核验（payload hash 不符 → TextMismatch，零写入）；
/// ③ 唯一后继 CAS（`codex_manual_resume` 主键冲突 → AlreadyResumed）；
/// ④ 后继行登记（同 ID 异载荷 → Conflict 整体回滚）；
/// ⑤′ 撤销旧动作尚未取得的首次写出权（复审 R-T1 两态 CAS：writer 已 claim →
/// 0 行，不建后继只收尾；撤销胜出 → 继续后继创建）；
/// ⑥ 解除屏障 / 定格旧动作：
///    - unknown 终态：清屏障 + 落 `barrier_force_released_at`（单调），**state/receipt
///      原样**（Unknown 事实不改写为 NotSent/Cancelled）；
///    - reserved 在飞：CAS reserved→unknown（结果不确定事实保持）+ 不置屏障 +
///      `barrier_force_released_at`（抑制未来屏障回置）；写出权已撤销，旧派发任务
///      在写出边界会被拦（零首次写出）；
///
/// ⑦ 审计一行（action=`manual_resume`）。
///
/// 任一步失败 → 全事务回滚（③④⑤⑥⑦ 无中间态可见）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn manual_resume_conn(
    conn: &Connection,
    old_action_id: &str,
    device_id: &str,
    device_name: &str,
    new_action_id: &str,
    payload_hash: &str,
    wire: &str,
    signature_applied: bool,
    reason: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<ManualResumeDao> {
    let Some(old) = get_row(conn, old_action_id)? else {
        return Ok(ManualResumeDao::NotFound);
    };
    if old.route == ControlRoute::DesktopUia {
        return Ok(ManualResumeDao::Conflict);
    }
    // ① 复核当前状态：已收敛 → 返回最新事实（不建后继、不重发）
    if matches!(
        old.state,
        ActionState::Accepted | ActionState::Rejected | ActionState::Cancelled
    ) {
        return Ok(ManualResumeDao::Converged(old));
    }
    if old.state == ActionState::Queued {
        return Ok(ManualResumeDao::Queued(old));
    }
    // ② 正文核验（同 ID 异载荷拒绝；先于一切写入）
    if old.payload_hash != payload_hash {
        return Ok(ManualResumeDao::TextMismatch(old));
    }
    let tx = conn.unchecked_transaction()?;
    // ⑤′ 复审 R-T1 + round 4（V2）：撤销旧动作**尚未取得**的首次写出权——按活
    // 状态分支的两态 CAS（先于后继创建）。单条 UPSERT 与 writer 的 claim CAS 同表
    // 同状态竞争（SQLite 写串行化 → 恰好一方胜出，无中间窗口）：
    // * 动作在途（reserved）：与 writer claim 真实竞争——`WHERE claimed_at IS NULL`；
    //   0 行 = 写右已先取得、尝试在飞 → WriteRightObtained（不建后继、定格不做——
    //   在途尝试不可撤回，HTTP 面映射 write_right_in_flight 待确认）；
    // * 动作已收尾（unknown）：收尾即演进清 claim（见 [`clear_write_claim_conn`]），
    //   claim 必为陈旧残留（正常不在场；「演进/清除」两语句窗口内的极端崩溃残留
    //   在此兜底）——撤销无条件胜出并顺手清残留 claim（`claimed_at = NULL`），知情
    //   新发出口（设计 §6.2 知情重复）不被已收尾的旧尝试堵死。
    let n = if old.state == ActionState::Unknown {
        tx.execute(
            "INSERT INTO codex_write_revoke (action_id, revoked_at, reason) VALUES (?1, ?2, ?3) \
 ON CONFLICT(action_id) DO UPDATE SET revoked_at = excluded.revoked_at, reason = excluded.reason, \
 claimed_at = NULL",
            params![old_action_id, now_ms, reason],
        )?
    } else {
        tx.execute(
            "INSERT INTO codex_write_revoke (action_id, revoked_at, reason) VALUES (?1, ?2, ?3) \
 ON CONFLICT(action_id) DO UPDATE SET revoked_at = excluded.revoked_at, reason = excluded.reason \
 WHERE claimed_at IS NULL",
            params![old_action_id, now_ms, reason],
        )?
    };
    if n == 0 {
        return Ok(ManualResumeDao::WriteRightObtained(old));
    }
    // ③ 唯一后继 CAS：主键冲突（插入 0 行）= 后继已存在（幂等重放 / 并发输家）
    let inserted = tx.execute(
        "INSERT INTO codex_manual_resume (old_action_id, successor_action_id, device_id, \
 resumed_at, reason) VALUES (?1, ?2, ?3, ?4, ?5) \
 ON CONFLICT(old_action_id) DO NOTHING",
        params![old_action_id, new_action_id, device_id, now_ms, reason],
    )?;
    if inserted == 0 {
        let successor: String = tx.query_row(
            "SELECT successor_action_id FROM codex_manual_resume WHERE old_action_id = ?1",
            params![old_action_id],
            |r| r.get(0),
        )?;
        return Ok(ManualResumeDao::AlreadyResumed(old, successor));
    }
    // ④ 后继行登记（同事务）：同 ID 同载荷幂等复用；异载荷 → 回滚
    let client_message_id = crate::services::codex_desktop_ipc::types::new_uuid();
    if let Some(existing) = get_row(&tx, new_action_id)? {
        let same = existing.thread_id == old.thread_id
            && existing.kind == "send"
            && existing.payload_hash == payload_hash;
        if !same {
            return Ok(ManualResumeDao::Conflict);
        }
    } else {
        insert_action_conn_signed(
            &tx,
            new_action_id,
            device_id,
            device_name,
            &old.thread_id,
            "send",
            None,
            None,
            payload_hash,
            Some(wire),
            Some(signature_applied),
            &client_message_id,
            now_ms,
        )?;
    }
    // ⑥ 解除屏障 / 定格旧动作（旧动作 state=Unknown 保持事实；屏障不再回置）
    let synthesized = ActionReceipt {
        action_id: old_action_id.to_string(),
        delivery: Delivery::UnknownDelivery,
        route: old.route,
        turn_id: None,
        envelope_id: None,
        // 理由码单源：router 常量（同 crate 常量跨层引用，避免字面量漂移）
        reason_code: Some(
            crate::services::codex_control::MANUAL_RESUME_DURING_DISPATCH_REASON.to_string(),
        ),
    };
    let synth_json = serde_json::to_string(&synthesized)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    if old.state == ActionState::Reserved {
        // 在飞：CAS 定格 unknown（结果不确定事实），不置屏障、抑制未来屏障
        tx.execute(
            "UPDATE codex_actions SET state = 'unknown', receipt_json = ?2, updated_at = ?3, compat_outstanding = 0, compat_message_id = NULL, compat_turn_id = NULL, barrier_force_released_at = ?3 WHERE action_id = ?1 AND state = 'reserved'",
            params![old_action_id, synth_json, now_ms],
        )?;
    } else {
        // unknown 终态：清屏障 + 单调解除标记；state/receipt 原样（Unknown 不改写）
        tx.execute(
            "UPDATE codex_actions SET compat_outstanding = 0, compat_message_id = NULL, compat_turn_id = NULL, compat_rollout_path = NULL, compat_rollout_baseline = NULL, compat_wire_hash = NULL, barrier_force_released_at = ?3, updated_at = ?3 WHERE action_id = ?1 AND compat_outstanding = 1 AND barrier_force_released_at IS NULL",
            params![old_action_id, now_ms, now_ms],
        )?;
    }
    // ⑦ 审计
    super::write_audit::record_conn_checked(
        &tx,
        now_ms,
        device_id,
        device_name,
        "codex",
        &old.thread_id,
        "codex_desktop_ipc",
        "manual_resume",
        &format!("manual_resume old={old_action_id} successor={new_action_id}"),
        "resumed",
    )?;
    tx.commit()?;
    let thread_id = old.thread_id.clone();
    let refreshed = get_row(conn, old_action_id)?.unwrap_or(old);
    Ok(ManualResumeDao::Resumed(refreshed, thread_id))
}

/// 人工继续撤销臂的定格落账（T 写出边界观察到撤销标记时：不写帧、定格 unknown、
/// **不置屏障**——屏障已由人工继续事务解除/抑制）。CAS reserved→unknown；
/// n=0 = 已被人工继续事务定格（幂等，仍算 Persisted）。
pub(crate) fn finish_manual_resume_unknown_conn(
    conn: &Connection,
    receipt: &ActionReceipt,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let receipt_json = serde_json::to_string(receipt)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let n = conn.execute(
        "UPDATE codex_actions SET state = 'unknown', receipt_json = ?2, updated_at = ?3, \
 compat_outstanding = 0, compat_turn_id = NULL, \
 frozen_text = NULL, frozen_signature_applied = NULL, \
 zero_write_at = NULL, zero_write_reason = NULL \
 WHERE action_id = ?1 AND state = 'reserved'",
        params![receipt.action_id, receipt_json, now_ms],
    )?;
    // 复审 round 4（V2）：撤销臂定格 unknown 同为收尾（manual_resume_revoked 行已
    // revoked、claimed_at 本为 NULL——清除幂等；write_guard_read_failed 可能残留
    // 早前尝试的 claim——零首写定格后同样演进）。保持不变量：unknown ⇒ 无在途 claim。
    clear_write_claim_conn(conn, &receipt.action_id)?;
    Ok(n > 0)
}

/// S4 补绑（设计 §6.1「优先通过原 clientUserMessageId 与正式实体补绑 Turn」）：
/// accepted 且屏障在册但缺 turnId 的行，经正式 userMessage 回显找到 Turn 后补绑
/// Turn 身份。**只补绑定槽位，不改写已受理事实**（state / receipt_json 原样）。
/// false = 已绑定 / 无屏障 / 已人工解除（单调）。
pub(crate) fn rebind_turn_conn(
    conn: &Connection,
    action_id: &str,
    turn_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE codex_actions SET compat_turn_id = ?2, updated_at = ?3 WHERE action_id = ?1 AND state = 'accepted' AND compat_outstanding = 1 AND compat_turn_id IS NULL AND barrier_force_released_at IS NULL",
        params![action_id, turn_id, now_ms],
    )?;
    Ok(n > 0)
}

// =====================================================
// 终态行保留清理（PR #165 复审 Important：表只增无清理）
// =====================================================
/// 墓碑化候选行选取（与 idx_codex_actions_terminal_retention partial index 同源，
/// EXPLAIN 回归测试用同一文本）：仅「无屏障在册的终态行」，按 updated_at 范围 SEEK
/// + LIMIT 早停。
const SQL_TOMBSTONE_CANDIDATES: &str = "SELECT seq FROM codex_actions \
 WHERE state IN ('accepted', 'rejected', 'cancelled') \
 AND compat_outstanding = 0 AND updated_at <= ?1 LIMIT ?2";

/// 终态行墓碑化（保留清理）：超过保留期的终态行**置空重载荷列**（queued_text 原文 /
/// receipt_json 回执 / compat_* 屏障与证据列），**绝不删行**——保留 actionId 重放
/// 幂等（墓碑行重放仍返回既有终态，见 router::completed_stored 的合成口径，绝不回
/// queued）。保留列：action_id/thread_id/kind/state/route/payload_hash（重放载荷
/// 比对靠它，清了会把幂等重放误判 Conflict）/设备/时间戳；`updated_at` 刷新为墓碑
/// 时刻（清扫收敛：同一行只实际写一次，周期触发无重复写放大）。
///
/// 两类豁免：① state='unknown' 行持有屏障语义，**永不**清理；② compat_outstanding=1
/// 的行（含 A 路 accepted 的 Turn 绑定——清 compat_turn_id 会断掉重启重建依据），
/// 屏障解除（reconcile / 人工）后自然进入下一轮清理范围。批量 LIMIT 分批，单次
/// 快 SQL，调用方（启动恢复 / 周期对账）不为此阻塞。返回本次墓碑化行数。
pub(crate) fn tombstone_expired_terminal_conn(
    conn: &Connection,
    retention_ms: i64,
    now_ms: i64,
    batch_limit: i64,
) -> rusqlite::Result<usize> {
    let cutoff = now_ms - retention_ms;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    // 只保存清理前确实存在的原回执。无回执的历史 accepted 不能推断出送达。
    tx.execute(
        &format!(
            "INSERT OR IGNORE INTO codex_uia_terminal_projection(action_id,receipt_json)
         SELECT action_id,receipt_json FROM codex_actions
         WHERE route='desktop_uia' AND state='accepted' AND receipt_json IS NOT NULL
           AND CASE WHEN json_valid(receipt_json) THEN
             json_extract(receipt_json,'$.delivery')='accepted'
             AND json_extract(receipt_json,'$.actionId')=action_id
             AND json_extract(receipt_json,'$.route')='desktop_uia'
           ELSE 0 END
           AND seq IN ({SQL_TOMBSTONE_CANDIDATES})"
        ),
        params![cutoff, batch_limit],
    )?;
    // 旧读面约定保留候选观察标记，现行投影优先使用完整原回执。
    tx.execute(
        &format!(
            "UPDATE codex_actions SET compat_wire_hash='uia_evidence:observed'
         WHERE route='desktop_uia' AND state='accepted'
           AND receipt_json LIKE '%\"desktop_uia_observed\"%'
           AND seq IN ({SQL_TOMBSTONE_CANDIDATES})"
        ),
        params![cutoff, batch_limit],
    )?;
    let sql = format!(
        "UPDATE codex_actions SET \
 queued_text = NULL, receipt_json = NULL, \
 frozen_text = NULL, frozen_signature_applied = NULL, \
 zero_write_at = NULL, zero_write_reason = NULL, \
 compat_message_id = NULL, compat_turn_id = NULL, compat_rollout_path = NULL, \
 compat_rollout_baseline = NULL, \
 compat_wire_hash = CASE WHEN compat_wire_hash = 'uia_evidence:observed' \
                         THEN compat_wire_hash ELSE NULL END, \
 updated_at = ?3 \
 WHERE seq IN ({SQL_TOMBSTONE_CANDIDATES})"
    );
    let changed = tx.execute(&sql, params![cutoff, batch_limit, now_ms])?;
    tx.commit()?;
    Ok(changed)
}

// =====================================================
// 审计词表映射（reserve 起始行 / handoff 降级行；终态行由 Task 8 bridge 落）
// =====================================================
fn audit_action_of(kind: &str) -> &'static str {
    match kind {
        "send" => "codex_send",
        // 命令审批与文件变更审批同属「批准类」动作（#172/T7 新增后者）
        "command_approval" | "file_change_approval" | "permissions_approval" => "codex_approve",
        "user_input" | "async_question" => "codex_answer",
        _ => "codex_send",
    }
}

/// 结构化 summary（计划 Task 8 口径：JSON {actionId,threadId,requestKey?}；
/// 不含正文/答案/凭据）
fn audit_summary(row: &ActionRow) -> String {
    let mut doc = serde_json::json!({
        "actionId": row.action_id,
        "threadId": row.thread_id,
    });
    if let Some(k) = row.request_key.as_deref() {
        doc["requestKey"] = serde_json::json!(k);
    }
    doc.to_string()
}

/// H01：把**原动作捕获**的效果目标写入动作行（register 之后、派发之前；幂等）。
pub(crate) fn bind_effect_target_conn(
    conn: &Connection,
    action_id: &str,
    probe_key: &str,
    package_sha256: &str,
    rule_version: u32,
) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE codex_actions
            SET effect_probe_key = ?2,
                effect_package_sha256 = ?3,
                effect_rule_version = ?4,
                updated_at = ?5
          WHERE action_id = ?1",
        rusqlite::params![
            action_id,
            probe_key,
            package_sha256,
            rule_version as i64,
            chrono::Utc::now().timestamp_millis(),
        ],
    )?;
    Ok(changed > 0)
}

/// H01：读取动作行上未结算的效果目标。
pub(crate) fn take_effect_target_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<(String, String, u32)>> {
    conn.query_row(
        "SELECT effect_probe_key, effect_package_sha256, effect_rule_version
           FROM codex_actions
          WHERE action_id = ?1
            AND effect_probe_key IS NOT NULL
            AND effect_package_sha256 IS NOT NULL
            AND effect_rule_version IS NOT NULL",
        rusqlite::params![action_id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as u32,
            ))
        },
    )
    .optional()
}

/// H01：结算后清空归属（一次性；防重复记成功）。
pub(crate) fn clear_effect_target_conn(conn: &Connection, action_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE codex_actions
            SET effect_probe_key = NULL,
                effect_package_sha256 = NULL,
                effect_rule_version = NULL
          WHERE action_id = ?1",
        rusqlite::params![action_id],
    )?;
    Ok(())
}

/// H05：**落账与同题占用结算同一事务**（崩溃不会留下「动作已终态、占用仍 in_flight」
/// 或反向的不一致）。仅当该动作确实占用过某题时才触碰 claims 表。
pub(crate) fn finish_and_settle_claim_conn(
    conn: &Connection,
    receipt: &ActionReceipt,
    turn_id: Option<&str>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    match receipt.delivery {
        Delivery::Accepted | Delivery::UnknownDelivery => {
            finish_with_turn_barrier_conn(&tx, receipt, turn_id, now_ms)?;
        }
        _ => {
            finish_conn(&tx, receipt, now_ms)?;
        }
    }
    let state = match receipt.delivery {
        Delivery::Accepted => Some("in_flight"),
        Delivery::UnknownDelivery => Some("unknown"),
        _ => None,
    };
    match state {
        Some(state) => {
            tx.execute(
                "UPDATE codex_interaction_claims SET state = ?2, updated_at = ?3
                 WHERE action_id = ?1 AND state <> 'answered'",
                rusqlite::params![receipt.action_id, state, now_ms],
            )?;
        }
        None => {
            tx.execute(
                "DELETE FROM codex_interaction_claims
                 WHERE action_id = ?1 AND state <> 'answered'",
                rusqlite::params![receipt.action_id],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// **历史兼容（D24 起新自动派发不再调用）**：同线程 FIFO 原子冻结；只领取同一
/// 设备的连续普通消息，设备权限沿用 canonical 复核。保留用于旧版本已写下的合发
/// 批次事实、迟到回执与人工继续的整批核对；新接力走单条 `reserve_conn`。
pub(crate) fn reserve_send_batch_conn(
    conn: &Connection,
    action_id: &str,
    now_ms: i64,
) -> rusqlite::Result<Option<String>> {
    let tx = conn.unchecked_transaction()?;
    let Some(head) = get_row(&tx, action_id)? else {
        return Ok(None);
    };
    if head.state != ActionState::Queued {
        return Ok(None);
    }
    let ids = {
        // 原生队列行在写前冻结事务内直接落 `reserved`（从不以 `queued` 提交），
        // 此处再显式排除 `desktop_native_queue` 作纵深防御：本通道绝不进入 IPC
        // FIFO / 批合并（契约 §2.1 触点表）。
        let mut stmt = tx.prepare("SELECT action_id FROM codex_actions WHERE thread_id=?1 AND state='queued' AND kind='send' AND route <> 'desktop_native_queue' ORDER BY seq")?;
        let result = stmt
            .query_map([&head.thread_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        result
    };
    if ids.first().map(String::as_str) != Some(action_id) {
        return Ok(None);
    }
    let mut members = Vec::new();
    let mut bytes = 0usize;
    for id in ids {
        let row = get_row(&tx, &id)?.ok_or(rusqlite::Error::InvalidQuery)?;
        if row.kind != "send" || row.device_id != head.device_id {
            break;
        }
        let raw = row
            .queued_text
            .as_deref()
            .ok_or(rusqlite::Error::InvalidQuery)?;
        let wire = if row.signature_applied.is_some() {
            raw.to_string()
        } else {
            crate::inject::normalize::compose_injection_flagged(&row.device_name, raw, true)
        };
        // 保守限制批次大小；单条原有预算仍由原派发通道校验。
        if !members.is_empty() && bytes + wire.len() + 2 > 64 * 1024 {
            break;
        }
        bytes += wire.len() + 2;
        members.push((row, wire));
    }
    if members.is_empty() {
        return Ok(None);
    }
    let wire = members
        .iter()
        .map(|(_, w)| w.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    for (row, text) in &members {
        let n = tx.execute("UPDATE codex_actions SET state='reserved', route='desktop_ipc', queued_text=NULL, frozen_text=queued_text, frozen_signature_applied=signature_applied, updated_at=?2 WHERE action_id=?1 AND state='queued'", params![row.action_id, now_ms])?;
        if n != 1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if members.len() > 1 {
            tx.execute("INSERT INTO codex_send_batch_members(member_id,leader_id,wire_text,signature_applied) VALUES (?1,?2,?3,?4)", params![row.action_id, action_id, text, row.signature_applied.unwrap_or(true)])?;
        }
        super::write_audit::record_conn_checked(
            &tx,
            now_ms,
            &row.device_id,
            &row.device_name,
            "codex",
            &row.thread_id,
            "codex_desktop_ipc",
            "send",
            &audit_summary(row),
            "reserved",
        )?;
    }
    tx.commit()?;
    Ok(Some(wire))
}

/// B2 事实初装载：有 stop 相关持久事实的 thread 集合（stop attempt 行 ∪ 停止类
/// 暂停屏障行）。无行 = 已证无 stop 事实，不进装载名单。
pub(crate) fn threads_with_stop_facts_conn(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT thread_id FROM codex_actions \
         WHERE stop_attempt_state IS NOT NULL OR stop_attempt_reason IS NOT NULL \
         UNION \
         SELECT DISTINCT thread_id FROM codex_queue_pause \
         WHERE pause_reason IN \
         ('interrupt_pending','interrupt_accepted','interrupt_uncertain','cancel_pending') \
         ORDER BY 1",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

/// B2 事实初装载：thread 级 stop attempt 在途判读——有 `claimed` 行 = 停止操作
/// 正在进行（running=true）；无任何 claimed 行 = 已证无在途（running=false）。
/// 只读真实 StopAttempt 行，不拿 modelActive/queuePaused 冒充。
pub(crate) fn thread_stop_running_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM codex_actions \
         WHERE thread_id = ?1 AND stop_attempt_state = 'claimed')",
        [thread_id],
        |r| r.get(0),
    )
}

/// B-R2（main review）：动作行 → 所属 thread（StopAttempt 写点回读线程用；
/// 行不在账 = None，调用方保留既有 Ok(false) 语义）。
pub(crate) fn action_thread_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT thread_id FROM codex_actions WHERE action_id = ?1",
        [action_id],
        |r| r.get(0),
    )
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn
    }

    const THREAD: &str = "0f1e2d3c-1111-4222-8333-444455556666";

    #[test]
    fn native_edit_revision_survives_restart_same_millisecond_aba_and_revocation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue.db");
        let c = Connection::open(&path).unwrap();
        crate::database::schema::init(&c).unwrap();
        crate::database::migration::migrate(&c).unwrap();
        c.execute(
            "INSERT INTO remote_devices (id,name,last_seen_at,revoked) VALUES ('dev','test',77,0)",
            [],
        )
        .unwrap();
        for id in ["entry", "unrelated"] {
            c.execute("INSERT INTO codex_actions (action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,queued_text,created_at,updated_at)
              VALUES (?1,'dev','phone',?2,'send','hash-a',?1,'queued','desktop_native_queue','A',77,77)",params![id,THREAD]).unwrap();
        }
        let revision = |c: &Connection, id: &str| {
            native_queue_edit_source_conn(c, id, "dev", THREAD, 77)
                .unwrap()
                .unwrap()
                .1
        };
        let edit = |c: &Connection, id: &str, rev: &str, text: &str, hash: &str| {
            edit_native_queue_local_conn(c, id, "dev", THREAD, text, hash, Some(rev), 77)
        };
        let a = revision(&c, "entry");
        edit(&c, "unrelated", &revision(&c, "unrelated"), "C", "hash-c")
            .unwrap()
            .unwrap();
        assert_eq!(revision(&c, "entry"), a);
        edit(&c, "entry", &a, "B", "hash-b").unwrap().unwrap();
        let b = revision(&c, "entry");
        edit(&c, "entry", &b, "A", "hash-a").unwrap().unwrap();
        drop(c);
        let c = Connection::open(&path).unwrap();
        let current = revision(&c, "entry");
        assert_ne!(current, a);
        assert_eq!(
            edit(&c, "entry", &a, "stale", "hash-s").unwrap(),
            Err(NativeEditRefusal::Stale)
        );
        c.execute_batch("CREATE TRIGGER test_audit_error BEFORE INSERT ON write_audit BEGIN SELECT RAISE(ABORT,'test'); END").unwrap();
        assert!(edit(&c, "entry", &current, "new", "hash-new").is_err());
        assert_eq!(
            native_queue_edit_source_conn(&c, "entry", "dev", THREAD, 77)
                .unwrap()
                .unwrap(),
            ("A".into(), current.clone())
        );
        c.execute("UPDATE remote_devices SET revoked=1 WHERE id='dev'", [])
            .unwrap();
        assert_eq!(
            native_queue_edit_source_conn(&c, "entry", "dev", THREAD, 77).unwrap(),
            Err(NativeEditRefusal::DeviceRefused)
        );
        assert_eq!(
            edit(&c, "entry", &current, "new", "hash-new").unwrap(),
            Err(NativeEditRefusal::DeviceRefused)
        );
    }

    fn async_active_store_fixture(route: Option<&str>) -> Connection {
        let c = mem();
        let has_route: i64 = c.query_row(
            "SELECT count(*) FROM pragma_table_info('codex_actions') WHERE name='async_answer_route'",
            [], |r| r.get(0),
        ).unwrap();
        assert_eq!(has_route, 1, "缺少持久异步答题路由列");
        resolution_source(&c);
        set_compat_dispatch_barrier_conn(
            &c,
            "source-a",
            Some("message-a"),
            Some("turn-a"),
            None,
            None,
            None,
            1300,
        )
        .unwrap();
        insert_action_conn(
            &c,
            "answer-b",
            "dev-1",
            "iPhone",
            THREAD,
            "async_question",
            None,
            None,
            "hash-b",
            Some("answer"),
            "cm-b",
            1400,
        )
        .unwrap();
        assert!(reserve_conn(&c, "answer-b", ControlRoute::DesktopIpc, 1500).unwrap());
        c.execute(
            "UPDATE codex_actions SET async_answer_route=?2 WHERE action_id=?1",
            params!["answer-b", route],
        )
        .unwrap();
        c
    }

    fn async_active_store_fence(c: &Connection, id: &str) -> (i64, Option<String>, Option<String>) {
        c.query_row(
            "SELECT compat_outstanding, compat_turn_id, compat_message_id FROM codex_actions WHERE action_id=?1",
            [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap()
    }

    type AsyncActiveStoreRawState = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
    );

    fn async_active_store_raw_state(c: &Connection, id: &str) -> AsyncActiveStoreRawState {
        c.query_row(
            "SELECT state, route, async_answer_route, effect_probe_key, effect_package_sha256, effect_rule_version, queued_text, compat_outstanding, compat_turn_id, compat_message_id, receipt_json FROM codex_actions WHERE action_id=?1",
            [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?)),
        ).unwrap()
    }

    fn async_active_store_audit_count(c: &Connection) -> i64 {
        c.query_row("SELECT count(*) FROM write_audit", [], |r| r.get(0))
            .unwrap()
    }

    fn async_active_store_queued() -> Connection {
        let c = mem();
        insert_action_conn(
            &c,
            "answer-b",
            "dev-1",
            "iPhone",
            THREAD,
            "async_question",
            None,
            None,
            "hash-b",
            Some("answer"),
            "cm-b",
            1400,
        )
        .unwrap();
        c
    }

    fn async_active_store_target() -> ObservedTarget {
        ObservedTarget {
            probe_key: "synthetic-probe".into(),
            package_sha256: "synthetic-sha".into(),
        }
    }

    #[test]
    fn async_active_review_unknown_queued_route_cannot_be_overwritten_by_reserve() {
        let c = async_active_store_queued();
        c.execute("UPDATE codex_actions SET async_answer_route='future_route', effect_probe_key='old', effect_package_sha256='old-sha', effect_rule_version=1 WHERE action_id='answer-b'", []).unwrap();
        let before = async_active_store_raw_state(&c, "answer-b");
        let audits = async_active_store_audit_count(&c);
        let result = reserve_async_answer_conn(
            &c,
            "answer-b",
            AsyncAnswerRoute::IdleStart,
            Some(&async_active_store_target()),
            1500,
        );
        assert!(result.is_err(), "未知非 NULL 路由不得被 reserve 覆盖");
        assert_eq!(async_active_store_raw_state(&c, "answer-b"), before);
        assert_eq!(async_active_store_audit_count(&c), audits);
    }

    #[test]
    fn async_active_store_reserve_audit_failure_rolls_back_route_effect_and_state() {
        let c = async_active_store_queued();
        let before = async_active_store_raw_state(&c, "answer-b");
        let audits = async_active_store_audit_count(&c);
        c.execute_batch("CREATE TEMP TRIGGER fail_async_reserve_audit BEFORE INSERT ON write_audit BEGIN SELECT RAISE(ABORT, 'synthetic audit failure'); END;").unwrap();
        assert!(reserve_async_answer_conn(
            &c,
            "answer-b",
            AsyncAnswerRoute::IdleStart,
            Some(&async_active_store_target()),
            1500
        )
        .is_err());
        assert_eq!(async_active_store_raw_state(&c, "answer-b"), before);
        assert_eq!(async_active_store_audit_count(&c), audits);
    }

    #[test]
    fn async_active_store_idle_reserve_freezes_effect_target() {
        let c = async_active_store_queued();
        let target = async_active_store_target();
        let audits = async_active_store_audit_count(&c);
        assert!(reserve_async_answer_conn(
            &c,
            "answer-b",
            AsyncAnswerRoute::IdleStart,
            Some(&target),
            1500
        )
        .unwrap());
        let row = async_active_store_raw_state(&c, "answer-b");
        assert_eq!(row.0, "reserved");
        assert_eq!(row.1, "desktop_ipc");
        assert_eq!(row.2.as_deref(), Some("idle_start"));
        assert_eq!(row.3.as_deref(), Some(target.probe_key.as_str()));
        assert_eq!(row.4.as_deref(), Some(target.package_sha256.as_str()));
        assert_eq!(row.5, Some(i64::from(CONTRACT_RULE_VERSION)));
        assert_eq!(async_active_store_audit_count(&c), audits + 1);
    }

    #[test]
    fn async_active_store_active_reserve_clears_existing_effect_target() {
        let c = async_active_store_queued();
        c.execute("UPDATE codex_actions SET effect_probe_key='old', effect_package_sha256='old-sha', effect_rule_version=1 WHERE action_id='answer-b'", []).unwrap();
        let audits = async_active_store_audit_count(&c);
        assert!(reserve_async_answer_conn(
            &c,
            "answer-b",
            AsyncAnswerRoute::ActiveSteer,
            Some(&async_active_store_target()),
            1500
        )
        .unwrap());
        let row = async_active_store_raw_state(&c, "answer-b");
        assert_eq!(row.0, "reserved");
        assert_eq!(row.2.as_deref(), Some("active_steer"));
        assert_eq!((row.3, row.4, row.5), (None, None, None));
        assert_eq!(async_active_store_audit_count(&c), audits + 1);
    }

    #[test]
    fn async_active_store_losing_reserve_cannot_replace_winner_route_or_effect() {
        let c = async_active_store_queued();
        assert!(reserve_async_answer_conn(
            &c,
            "answer-b",
            AsyncAnswerRoute::IdleStart,
            Some(&async_active_store_target()),
            1500
        )
        .unwrap());
        let before = async_active_store_raw_state(&c, "answer-b");
        let audits = async_active_store_audit_count(&c);
        assert!(!reserve_async_answer_conn(
            &c,
            "answer-b",
            AsyncAnswerRoute::ActiveSteer,
            None,
            1600
        )
        .unwrap());
        assert_eq!(async_active_store_raw_state(&c, "answer-b"), before);
        assert_eq!(async_active_store_audit_count(&c), audits);
    }

    #[test]
    fn async_active_store_retracted_action_cannot_freeze_route_or_effect() {
        let c = async_active_store_queued();
        assert!(retract_conn(&c, "answer-b", "dev-1", 1500).unwrap());
        let before = async_active_store_raw_state(&c, "answer-b");
        let audits = async_active_store_audit_count(&c);
        assert!(!reserve_async_answer_conn(
            &c,
            "answer-b",
            AsyncAnswerRoute::IdleStart,
            Some(&async_active_store_target()),
            1600
        )
        .unwrap());
        assert_eq!(async_active_store_raw_state(&c, "answer-b"), before);
        assert_eq!(async_active_store_audit_count(&c), audits);
    }

    fn async_active_store_receipt(delivery: Delivery) -> ActionReceipt {
        ActionReceipt {
            action_id: "answer-b".into(),
            delivery,
            route: ControlRoute::DesktopIpc,
            turn_id: Some("turn-a".into()),
            envelope_id: None,
            reason_code: None,
        }
    }

    #[test]
    fn async_active_store_finish_results_preserve_old_fence() {
        for delivery in [
            Delivery::Accepted,
            Delivery::UnknownDelivery,
            Delivery::Rejected,
            Delivery::NotSent,
        ] {
            let c = async_active_store_fixture(Some("active_steer"));
            let old = async_active_store_fence(&c, "source-a");
            finish_and_settle_claim_conn(
                &c,
                &async_active_store_receipt(delivery),
                Some("turn-a"),
                2000,
            )
            .unwrap();
            assert_eq!(
                async_active_store_fence(&c, "answer-b"),
                (0, None, None),
                "{delivery:?}"
            );
            assert_eq!(
                async_active_store_fence(&c, "source-a"),
                old,
                "{delivery:?}"
            );
        }
    }

    #[test]
    fn async_active_store_direct_finish_and_late_results_do_not_bind_turn() {
        for late in [false, true] {
            let c = async_active_store_fixture(Some("active_steer"));
            let old = async_active_store_fence(&c, "source-a");
            let receipt = async_active_store_receipt(Delivery::Accepted);
            if late {
                assert_eq!(recover_reserved_conn(&c, 2000).unwrap(), 1);
                assert!(finish_late_result_conn(&c, &receipt, 2100).unwrap());
            } else {
                finish_with_turn_barrier_conn(&c, &receipt, Some("turn-a"), 2100).unwrap();
            }
            assert_eq!(
                async_active_store_fence(&c, "answer-b"),
                (0, None, None),
                "late={late}"
            );
            assert_eq!(async_active_store_fence(&c, "source-a"), old);
        }
    }

    #[test]
    fn async_active_store_recovery_preserves_idle_and_legacy_fences() {
        for route in [Some("active_steer"), Some("idle_start"), None] {
            for stale in [false, true] {
                let c = async_active_store_fixture(route);
                let old = async_active_store_fence(&c, "source-a");
                if stale {
                    assert_eq!(
                        mark_stale_reserved_unknown_conn(&c, 1000, 3000)
                            .unwrap()
                            .action_rows()
                            .count(),
                        1
                    );
                } else {
                    assert_eq!(recover_reserved_conn(&c, 3000).unwrap(), 1);
                }
                assert_eq!(
                    get_row(&c, "answer-b").unwrap().unwrap().state,
                    ActionState::Unknown
                );
                let expected = if route == Some("active_steer") { 0 } else { 1 };
                assert_eq!(
                    async_active_store_fence(&c, "answer-b").0,
                    expected,
                    "route={route:?}, stale={stale}"
                );
                assert_eq!(async_active_store_fence(&c, "source-a"), old);
            }
        }
    }

    #[test]
    fn async_active_store_compat_turn_rebinding_cannot_create_fence() {
        let c = async_active_store_fixture(Some("active_steer"));
        let old = async_active_store_fence(&c, "source-a");
        set_compat_dispatch_barrier_conn(
            &c,
            "answer-b",
            None,
            Some("turn-a"),
            None,
            None,
            None,
            2000,
        )
        .unwrap();
        assert_eq!(async_active_store_fence(&c, "answer-b"), (0, None, None));
        assert_eq!(async_active_store_fence(&c, "source-a"), old);
    }

    #[test]
    fn async_active_store_unknown_route_cannot_settle_as_idle() {
        let c = async_active_store_fixture(Some("idle_start"));
        c.execute(
            "UPDATE codex_actions SET async_answer_route='future_route' WHERE action_id='answer-b'",
            [],
        )
        .unwrap();
        let before = async_active_store_raw_state(&c, "answer-b");
        let old_fence = async_active_store_fence(&c, "source-a");
        let audit_before = async_active_store_audit_count(&c);
        let result = finish_and_settle_claim_conn(
            &c,
            &async_active_store_receipt(Delivery::Accepted),
            Some("turn-a"),
            2000,
        );
        assert!(result.is_err(), "未知路由不得按 idle 落账");
        assert_eq!(async_active_store_raw_state(&c, "answer-b"), before);
        assert_eq!(async_active_store_fence(&c, "source-a"), old_fence);
        assert_eq!(async_active_store_audit_count(&c), audit_before);
    }

    #[test]
    fn checked_mint_waiting_for_sqlite_write_lock_rejects_expired_intent() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        static WRITE_LOCK_OBSERVED: AtomicBool = AtomicBool::new(false);
        fn observe_busy(_: i32) -> bool {
            WRITE_LOCK_OBSERVED.store(true, Ordering::SeqCst);
            std::thread::yield_now();
            true
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("checked-mint.db");
        let conn = Connection::open(&path).unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        insert(&conn, "mint-expired-q", Some("selected"), 1000);
        let audit_before: i64 = conn
            .query_row("SELECT COUNT(*) FROM write_audit", [], |r| r.get(0))
            .unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        WRITE_LOCK_OBSERVED.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(2);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut contender = Connection::open(path).unwrap();
            contender.busy_handler(Some(observe_busy)).unwrap();
            started_tx.send(Instant::now() < deadline).unwrap();
            mint_bypass_grant_attempt_checked_conn(
                &contender,
                "mint-expired-q",
                THREAD,
                None,
                || (Instant::now() < deadline).then_some(2000),
            )
        });
        assert!(
            started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            "入口时意图仍有效"
        );
        while !WRITE_LOCK_OBSERVED.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "未观察到真实 SQLite 写锁争用");
            std::thread::yield_now();
        }
        // 等待固定单调截止，而非以任意延时猜测锁争用已经发生。
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        assert!(Instant::now() >= deadline);
        conn.execute_batch("COMMIT").unwrap();
        assert!(matches!(
            worker.join().unwrap().unwrap(),
            CheckedMutation::StaleIntent
        ));
        let grants: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM codex_bypass_grant WHERE action_id='mint-expired-q'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let audit_after: i64 = conn
            .query_row("SELECT COUNT(*) FROM write_audit", [], |r| r.get(0))
            .unwrap();
        assert_eq!(grants, 0, "过期意图不得新增 grant");
        assert_eq!(audit_after, audit_before, "过期意图不得新增业务审计");
        assert!(
            matches!(
                mint_bypass_grant_attempt_checked_conn(
                    &conn,
                    "mint-expired-q",
                    THREAD,
                    None,
                    || Some(3000)
                )
                .unwrap(),
                CheckedMutation::Applied(1)
            ),
            "后继有效授权仍可推进"
        );
    }

    fn insert(conn: &Connection, action_id: &str, text: Option<&str>, now: i64) -> ActionRow {
        insert_action_conn(
            conn, action_id, "dev-1", "iPhone", THREAD, "send", None, None, "hash", text, "cm-1",
            now,
        )
        .unwrap()
    }

    const RESOLUTION_HOST: &str = "host-1";

    fn resolution_scope() -> ThreadKey {
        ThreadKey {
            host_id: RESOLUTION_HOST.into(),
            thread_id: THREAD.into(),
        }
    }

    fn resolution_source(c: &Connection) {
        insert(c, "source-a", Some("source"), 1000);
        assert!(reserve_conn(c, "source-a", ControlRoute::DesktopIpc, 1100).unwrap());
        let unknown = ActionReceipt {
            action_id: "source-a".into(),
            delivery: Delivery::UnknownDelivery,
            route: ControlRoute::DesktopIpc,
            turn_id: None,
            envelope_id: None,
            reason_code: Some("timeout".into()),
        };
        finish_with_turn_barrier_conn(c, &unknown, None, 1200).unwrap();
    }

    #[test]
    fn formal_echo_returning_reports_busy_until_the_update_can_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("formal-echo.sqlite");
        let writer = Connection::open(&path).unwrap();
        let journal: String = writer
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "delete");
        writer.busy_timeout(std::time::Duration::ZERO).unwrap();
        let _ = crate::database::schema::init(&writer);
        crate::database::migration::migrate(&writer).unwrap();
        resolution_source(&writer);
        let original = get_row(&writer, "source-a").unwrap().unwrap();
        assert_eq!(original.state, ActionState::Unknown);
        assert!(original.compat_outstanding);
        assert_eq!(original.compat_turn_id, None);
        let receipt = ActionReceipt {
            action_id: original.action_id.clone(),
            delivery: Delivery::Accepted,
            route: ControlRoute::DesktopIpc,
            turn_id: Some("turn-a".into()),
            envelope_id: None,
            reason_code: Some("read_verify".into()),
        };

        let reader = Connection::open(&path).unwrap();
        let read_tx = reader.unchecked_transaction().unwrap();
        assert_eq!(
            get_row(&read_tx, "source-a").unwrap().unwrap().state,
            ActionState::Unknown
        );
        // DELETE journal 允许 writer 先更新，提交时才因读事务的共享锁返回 BUSY。
        let attempt = || {
            finish_formal_echo_conn(
                &writer,
                &receipt,
                THREAD,
                &original.client_message_id,
                false,
                1300,
            )
        };
        let blocked = attempt();
        read_tx.commit().unwrap();
        let after_busy = get_row(&reader, "source-a").unwrap().unwrap();
        assert_eq!(after_busy.state, ActionState::Unknown);
        assert!(after_busy.compat_outstanding);
        assert_eq!(after_busy.compat_turn_id, None);
        assert_eq!(
            after_busy.receipt.unwrap().delivery,
            Delivery::UnknownDelivery
        );
        assert!(
            matches!(&blocked, Err(rusqlite::Error::SqliteFailure(error, _))
                if error.extended_code == rusqlite::ffi::SQLITE_BUSY),
            "提交失败必须如实返回 SQLITE_BUSY，账本仍是 Unknown，实际返回 {blocked:?}"
        );

        assert_eq!(attempt().unwrap(), Some(true));
        let persisted = get_row(&reader, "source-a").unwrap().unwrap();
        assert_eq!(persisted.state, ActionState::Accepted);
        assert!(persisted.compat_outstanding);
        assert_eq!(persisted.compat_turn_id.as_deref(), Some("turn-a"));
        let persisted_receipt = persisted.receipt.unwrap();
        assert_eq!(persisted_receipt.action_id, receipt.action_id);
        assert_eq!(persisted_receipt.delivery, receipt.delivery);
        assert_eq!(persisted_receipt.turn_id, receipt.turn_id);
    }

    fn resolution_count(c: &Connection, reason: &str) -> i64 {
        c.query_row(
            "SELECT count(*) FROM codex_barrier_resolutions WHERE reason = ?1",
            [reason],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn resolve_verified(c: &Connection) -> rusqlite::Result<bool> {
        resolve_barrier_verified_conn(c, &resolution_scope(), "source-a", "turn-a", 2000)
    }

    fn takeover(c: &Connection, target: &str, attempt: i64) -> rusqlite::Result<bool> {
        reserve_with_barrier_takeover_conn(
            c,
            &resolution_scope(),
            "source-a",
            target,
            attempt,
            ControlRoute::DesktopIpc,
            2000,
        )
    }

    fn reserved_audit_count(c: &Connection, action_id: &str) -> i64 {
        c.query_row(
            "SELECT count(*) FROM write_audit WHERE result = 'reserved' AND json_extract(summary, '$.actionId') = ?1",
            [action_id],
            |r| r.get(0),
        ).unwrap()
    }

    fn sources_fixture(c: &Connection) {
        resolution_source(c);
        insert(c, "source-b", Some("source-b"), 1250);
        c.execute("UPDATE codex_actions SET state = 'unknown', compat_outstanding = 1 WHERE action_id = 'source-b'", []).unwrap();
        insert(c, "target-b", Some("target"), 1300);
        mint_bypass_grant_conn(c, "target-b", THREAD, 1400).unwrap();
    }

    fn takeover_sources(c: &Connection, sources: &[String]) -> rusqlite::Result<bool> {
        reserve_with_barrier_takeover_sources_conn(
            c,
            &resolution_scope(),
            sources,
            "target-b",
            1,
            ControlRoute::DesktopIpc,
            2000,
        )
    }

    fn assert_target_fence_rejects(sources: &[String]) {
        let c = mem();
        resolution_source(&c);
        insert(&c, "target-b", Some("target wire"), 1300);
        set_compat_fence_conn(&c, "target-b", Some("cm-fence"), Some("turn-fence"), 1350).unwrap();
        assert!(claim_stop_attempt_conn(&c, "target-b", 1360).unwrap());
        assert_eq!(
            mint_bypass_grant_attempt_conn(&c, "target-b", THREAD, 1400).unwrap(),
            1
        );
        let before = get_row(&c, "target-b").unwrap().unwrap();
        assert_eq!(before.state, ActionState::Queued);
        assert!(before.compat_outstanding);
        let source_before = get_row(&c, "source-a").unwrap().unwrap();
        let result = takeover_sources(&c, sources).unwrap();
        let after = get_row(&c, "target-b").unwrap().unwrap();
        let source_after = get_row(&c, "source-a").unwrap().unwrap();
        assert_eq!(
            (
                result,
                after.state,
                after.route,
                after.queued_text,
                after.compat_outstanding,
                after.compat_message_id,
                after.compat_turn_id,
                stop_attempt_phase_conn(&c, "target-b").unwrap(),
                grant_attempt_and_consumed(&c, "target-b"),
                reserved_audit_count(&c, "target-b"),
                resolution_count(&c, "explicit_takeover"),
                (source_after.state, source_after.compat_outstanding),
            ),
            (
                false,
                before.state,
                before.route,
                before.queued_text,
                before.compat_outstanding,
                before.compat_message_id,
                before.compat_turn_id,
                StopAttemptPhase::Claimed,
                (1, None),
                0,
                0,
                (source_before.state, source_before.compat_outstanding),
            ),
            "目标自身 fence 不得被任何源集合越过: {sources:?}"
        );
    }

    #[test]
    fn barrier_takeover_target_fence_empty_sources_preserves_target_and_grant() {
        assert_target_fence_rejects(&[]);
    }

    #[test]
    fn barrier_takeover_target_fence_self_source_preserves_target_and_grant() {
        assert_target_fence_rejects(&["target-b".into()]);
    }

    #[test]
    fn barrier_takeover_target_fence_external_source_preserves_target_and_grant() {
        assert_target_fence_rejects(&["source-a".into()]);
    }

    #[test]
    fn barrier_takeover_target_fence_clean_target_zero_delivery_can_retry_with_new_grant() {
        let c = mem();
        resolution_source(&c);
        insert(&c, "target-b", Some("target wire"), 1300);
        let sources = vec!["source-a".to_string()];
        let first = mint_bypass_grant_attempt_conn(&c, "target-b", THREAD, 1400).unwrap();
        assert_eq!(first, 1);
        assert!(takeover_sources(&c, &sources).unwrap());
        assert!(requeue_after_busy_conn(&c, "target-b", "target wire", false, 2100).unwrap());
        let queued = get_row(&c, "target-b").unwrap().unwrap();
        assert_eq!(queued.state, ActionState::Queued);
        assert_eq!(queued.queued_text.as_deref(), Some("target wire"));
        assert!(!queued.compat_outstanding);
        let second = mint_bypass_grant_attempt_conn(&c, "target-b", THREAD, 2200).unwrap();
        assert_eq!(second, 2);
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (2, None));
        assert!(reserve_with_barrier_takeover_sources_conn(
            &c,
            &resolution_scope(),
            &sources,
            "target-b",
            second,
            ControlRoute::DesktopIpc,
            2300,
        )
        .unwrap());
        assert_eq!(
            get_row(&c, "target-b").unwrap().unwrap().state,
            ActionState::Reserved
        );
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (2, Some(2300)));
        assert_eq!(reserved_audit_count(&c, "target-b"), 2);
        assert_eq!(resolution_count(&c, "explicit_takeover"), 2);
        let source = get_row(&c, "source-a").unwrap().unwrap();
        assert_eq!(source.state, ActionState::Unknown);
        assert!(source.compat_outstanding);
    }

    #[test]
    fn barrier_takeover_sources_reserves_once_and_records_every_source() {
        let c = mem();
        sources_fixture(&c);
        let sources = vec!["source-a".into(), "source-b".into(), "source-a".into()];
        assert!(
            takeover_sources(&c, &sources).unwrap(),
            "首次授权必须成功预留"
        );
        assert_eq!(
            get_row(&c, "target-b").unwrap().unwrap().state,
            ActionState::Reserved
        );
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (1, Some(2000)));
        assert_eq!(reserved_audit_count(&c, "target-b"), 1);
        let rows: Vec<(String, String, i64)> = c.prepare("SELECT source_action_id, target_action_id, grant_attempt FROM codex_barrier_resolutions WHERE reason = 'explicit_takeover' ORDER BY source_action_id").unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
        assert_eq!(
            rows,
            vec![
                ("source-a".into(), "target-b".into(), 1),
                ("source-b".into(), "target-b".into(), 1)
            ]
        );
        for id in ["source-a", "source-b"] {
            let row = get_row(&c, id).unwrap().unwrap();
            assert_eq!(row.state, ActionState::Unknown);
            assert!(row.compat_outstanding);
        }
        assert!(!takeover_sources(&c, &sources).unwrap());
        assert_eq!(reserved_audit_count(&c, "target-b"), 1);
        assert_eq!(resolution_count(&c, "explicit_takeover"), 2);
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (1, Some(2000)));
    }

    #[test]
    fn barrier_takeover_sources_empty_reserves_without_fake_resolution() {
        let c = mem();
        insert(&c, "target-b", Some("target"), 1300);
        mint_bypass_grant_conn(&c, "target-b", THREAD, 1400).unwrap();
        assert!(takeover_sources(&c, &[]).unwrap(), "空源也须处理选中动作");
        assert_eq!(
            get_row(&c, "target-b").unwrap().unwrap().state,
            ActionState::Reserved
        );
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (1, Some(2000)));
        assert_eq!(reserved_audit_count(&c, "target-b"), 1);
        assert_eq!(resolution_count(&c, "explicit_takeover"), 0);
        assert!(!takeover_sources(&c, &[]).unwrap());
    }

    #[test]
    fn barrier_takeover_sources_later_insert_failure_rolls_back_every_source() {
        let c = mem();
        sources_fixture(&c);
        c.execute_batch("CREATE TEMP TRIGGER fail_second_source BEFORE INSERT ON codex_barrier_resolutions WHEN NEW.reason = 'explicit_takeover' AND NEW.source_action_id = 'source-b' BEGIN SELECT RAISE(ABORT, 'second_source_injected'); END;").unwrap();
        let result = takeover_sources(&c, &["source-a".into(), "source-b".into()]);
        assert_eq!(
            get_row(&c, "target-b").unwrap().unwrap().state,
            ActionState::Queued
        );
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (1, None));
        assert_eq!(reserved_audit_count(&c, "target-b"), 0);
        assert_eq!(resolution_count(&c, "explicit_takeover"), 0);
        for id in ["source-a", "source-b"] {
            let row = get_row(&c, id).unwrap().unwrap();
            assert_eq!(row.state, ActionState::Unknown);
            assert!(row.compat_outstanding);
        }
        let error = result.expect_err("必须真正命中第二源触发器，不能用未执行当作回滚");
        assert!(
            error.to_string().contains("second_source_injected"),
            "{error}"
        );
    }

    #[test]
    fn barrier_resolution_verified_conflicting_scope_or_evidence_is_not_idempotent() {
        let c = mem();
        resolution_source(&c);
        assert!(resolve_verified(&c).unwrap());
        let mut wrongly_accepted = Vec::new();
        for (host, thread, evidence) in [
            ("other-host", THREAD, "turn-a"),
            (RESOLUTION_HOST, "other-thread", "turn-a"),
            (RESOLUTION_HOST, THREAD, "turn-other"),
        ] {
            let scope = ThreadKey {
                host_id: host.into(),
                thread_id: thread.into(),
            };
            if matches!(
                resolve_barrier_verified_conn(&c, &scope, "source-a", evidence, 2100),
                Ok(true)
            ) {
                wrongly_accepted.push((host, thread, evidence));
            }
        }
        assert_eq!(resolution_count(&c, "verified_complete"), 1);
        assert!(!get_row(&c, "source-a").unwrap().unwrap().compat_outstanding);
        assert!(
            wrongly_accepted.is_empty(),
            "冲突不得视作相同事实: {wrongly_accepted:?}"
        );
    }

    #[test]
    fn barrier_resolution_verified_rejects_missing_or_foreign_source() {
        let c = mem();
        resolution_source(&c);
        let foreign = ThreadKey {
            host_id: RESOLUTION_HOST.into(),
            thread_id: "other-thread".into(),
        };
        for (scope, source) in [(&resolution_scope(), "missing"), (&foreign, "source-a")] {
            assert!(!matches!(
                resolve_barrier_verified_conn(&c, scope, source, "turn-a", 2000),
                Ok(true)
            ));
        }
        assert_eq!(resolution_count(&c, "verified_complete"), 0);
        assert!(get_row(&c, "source-a").unwrap().unwrap().compat_outstanding);
    }

    #[test]
    fn barrier_resolution_takeover_rejects_missing_or_foreign_source() {
        let mut violations = Vec::new();
        for source in ["missing", "foreign-source"] {
            let c = mem();
            insert(&c, "foreign-source", None, 1000);
            c.execute("UPDATE codex_actions SET thread_id = 'foreign-thread', state = 'unknown', compat_outstanding = 1 WHERE action_id = 'foreign-source'", []).unwrap();
            insert(&c, "target-b", Some("b"), 1300);
            mint_bypass_grant_conn(&c, "target-b", THREAD, 1400).unwrap();
            let result = reserve_with_barrier_takeover_conn(
                &c,
                &resolution_scope(),
                source,
                "target-b",
                1,
                ControlRoute::DesktopIpc,
                2000,
            );
            let state = get_row(&c, "target-b").unwrap().unwrap().state;
            let grant = grant_attempt_and_consumed(&c, "target-b");
            let resolutions = resolution_count(&c, "explicit_takeover");
            let audits = reserved_audit_count(&c, "target-b");
            if matches!(result, Ok(true))
                || state != ActionState::Queued
                || grant != (1, None)
                || resolutions != 0
                || audits != 0
            {
                violations.push(format!("{source}: result={result:?}, state={state:?}, grant={grant:?}, resolutions={resolutions}, audits={audits}"));
            }
        }
        assert!(
            violations.is_empty(),
            "无效源不得放行或产生副作用: {violations:?}"
        );
    }

    #[test]
    fn barrier_resolution_takeover_rejects_foreign_target() {
        let c = mem();
        resolution_source(&c);
        insert(&c, "target-b", Some("b"), 1300);
        c.execute(
            "UPDATE codex_actions SET thread_id = 'foreign-thread' WHERE action_id = 'target-b'",
            [],
        )
        .unwrap();
        mint_bypass_grant_conn(&c, "target-b", THREAD, 1400).unwrap();
        assert!(!matches!(takeover(&c, "target-b", 1), Ok(true)));
        assert_eq!(
            get_row(&c, "target-b").unwrap().unwrap().state,
            ActionState::Queued
        );
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (1, None));
        assert_eq!(resolution_count(&c, "explicit_takeover"), 0);
        assert_eq!(reserved_audit_count(&c, "target-b"), 0);
    }

    #[test]
    fn barrier_resolution_audit_failure_rolls_back_takeover() {
        let c = mem();
        resolution_source(&c);
        insert(&c, "target-b", Some("b"), 1300);
        mint_bypass_grant_conn(&c, "target-b", THREAD, 1400).unwrap();
        c.execute_batch("CREATE TEMP TRIGGER fail_takeover_audit BEFORE INSERT ON write_audit BEGIN SELECT RAISE(ABORT, 'takeover audit failure'); END;").unwrap();
        let err = takeover(&c, "target-b", 1).expect_err("必须触发审计写失败");
        assert!(err.to_string().contains("takeover audit failure"));
        assert_eq!(
            get_row(&c, "target-b").unwrap().unwrap().state,
            ActionState::Queued
        );
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (1, None));
        assert_eq!(resolution_count(&c, "explicit_takeover"), 0);
        assert_eq!(reserved_audit_count(&c, "target-b"), 0);
    }

    #[test]
    fn barrier_resolution_verified_is_atomic_and_idempotent() {
        let c = mem();
        resolution_source(&c);
        let before = get_row(&c, "source-a")
            .unwrap()
            .unwrap()
            .barrier_force_released_at;
        resolve_verified(&c).unwrap();
        resolve_verified(&c).unwrap();
        assert_eq!(resolution_count(&c, "verified_complete"), 1);
        let source = get_row(&c, "source-a").unwrap().unwrap();
        assert!(!source.compat_outstanding);
        assert_eq!(source.state, ActionState::Unknown);
        assert_eq!(source.barrier_force_released_at, before);
        let scope: (String, Option<String>, Option<i64>) = c.query_row(
            "SELECT evidence_turn_id, target_action_id, grant_attempt FROM codex_barrier_resolutions WHERE reason = 'verified_complete'",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(scope, ("turn-a".into(), None, None));
        let duplicate = c.execute(
            "INSERT INTO codex_barrier_resolutions (host_id, thread_id, source_action_id, reason, evidence_turn_id, target_action_id, grant_attempt, resolved_at) VALUES (?1, ?2, 'source-a', 'verified_complete', 'turn-a', NULL, NULL, 2001)",
            params![RESOLUTION_HOST, THREAD],
        );
        assert!(duplicate.is_err(), "NULL 列不得使 verified 唯一性失效");
    }

    #[test]
    fn barrier_resolution_takeover_is_target_attempt_scoped() {
        let c = mem();
        resolution_source(&c);
        insert(&c, "target-b", Some("b"), 1300);
        insert(&c, "target-c", Some("c"), 1300);
        mint_bypass_grant_conn(&c, "target-b", THREAD, 1400).unwrap();
        assert!(
            takeover(&c, "target-b", 1).unwrap(),
            "仅本次成功预留并消费授权可返回 true"
        );
        assert_eq!(reserved_audit_count(&c, "target-b"), 1);
        let consumed_before = grant_attempt_and_consumed(&c, "target-b");
        assert!(
            !takeover(&c, "target-b", 1).unwrap(),
            "重复调用不得再次许可派发"
        );
        assert_eq!(reserved_audit_count(&c, "target-b"), 1);
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), consumed_before);
        assert_eq!(resolution_count(&c, "explicit_takeover"), 1);
        let scope: (String, i64, Option<String>) = c.query_row(
            "SELECT target_action_id, grant_attempt, evidence_turn_id FROM codex_barrier_resolutions WHERE reason = 'explicit_takeover'",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(scope, ("target-b".into(), 1, None));
        assert_eq!(
            get_row(&c, "target-b").unwrap().unwrap().state,
            ActionState::Reserved
        );
        assert_eq!(grant_attempt_and_consumed(&c, "target-b").0, 1);
        assert!(grant_attempt_and_consumed(&c, "target-b").1.is_some());
        assert_eq!(
            get_row(&c, "source-a").unwrap().unwrap().state,
            ActionState::Unknown
        );
        assert!(get_row(&c, "source-a").unwrap().unwrap().compat_outstanding);
        assert!(!takeover(&c, "target-c", 1).unwrap());
        assert!(!takeover(&c, "target-b", 2).unwrap());
        assert_eq!(
            get_row(&c, "target-c").unwrap().unwrap().state,
            ActionState::Queued
        );
        let duplicate = c.execute(
            "INSERT INTO codex_barrier_resolutions (host_id, thread_id, source_action_id, reason, evidence_turn_id, target_action_id, grant_attempt, resolved_at) VALUES (?1, ?2, 'source-a', 'explicit_takeover', NULL, 'target-b', 1, 2001)",
            params![RESOLUTION_HOST, THREAD],
        );
        assert!(duplicate.is_err(), "同源、目标和 attempt 不得重复");
    }

    #[test]
    fn barrier_resolution_late_result_cannot_revive_verified_fence() {
        let c = mem();
        resolution_source(&c);
        // 模拟先前已持久化的核销前提，不借助待测写入入口。
        c.execute("INSERT INTO codex_barrier_resolutions (host_id, thread_id, source_action_id, reason, evidence_turn_id, target_action_id, grant_attempt, resolved_at) VALUES (?1, ?2, 'source-a', 'verified_complete', 'turn-a', NULL, NULL, 2000)", params![RESOLUTION_HOST, THREAD]).unwrap();
        c.execute(
            "UPDATE codex_actions SET compat_outstanding = 0 WHERE action_id = 'source-a'",
            [],
        )
        .unwrap();
        let receipt = ActionReceipt {
            action_id: "source-a".into(),
            delivery: Delivery::Accepted,
            route: ControlRoute::DesktopIpc,
            turn_id: Some("turn-a".into()),
            envelope_id: Some("late-envelope".into()),
            reason_code: None,
        };
        assert!(finish_late_result_conn(&c, &receipt, 2100).unwrap());
        let source = get_row(&c, "source-a").unwrap().unwrap();
        assert_eq!(source.state, ActionState::Accepted);
        assert_eq!(source.receipt.unwrap().turn_id.as_deref(), Some("turn-a"));
        assert!(!source.compat_outstanding, "迟到结果不得复活已核销屏障");
        assert_eq!(source.barrier_force_released_at, None);
    }

    #[test]
    fn barrier_resolution_transaction_failure_rolls_back_all_effects() {
        let c = mem();
        resolution_source(&c);
        c.execute_batch("CREATE TEMP TRIGGER fail_verified BEFORE UPDATE OF compat_outstanding ON codex_actions WHEN OLD.action_id = 'source-a' BEGIN SELECT RAISE(ABORT, 'test failure'); END;").unwrap();
        let verified_error = resolve_verified(&c);
        assert_eq!(resolution_count(&c, "verified_complete"), 0);
        assert!(get_row(&c, "source-a").unwrap().unwrap().compat_outstanding);
        c.execute_batch("DROP TRIGGER fail_verified;").unwrap();
        insert(&c, "target-b", Some("b"), 1300);
        mint_bypass_grant_conn(&c, "target-b", THREAD, 1400).unwrap();
        c.execute_batch("CREATE TEMP TRIGGER fail_reserve BEFORE UPDATE OF state ON codex_actions WHEN OLD.action_id = 'target-b' BEGIN SELECT RAISE(ABORT, 'test failure'); END;").unwrap();
        let takeover_error = takeover(&c, "target-b", 1);
        assert_eq!(resolution_count(&c, "explicit_takeover"), 0);
        assert_eq!(
            get_row(&c, "target-b").unwrap().unwrap().state,
            ActionState::Queued
        );
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), (1, None));
        for (operation, result) in [("verified", verified_error), ("takeover", takeover_error)] {
            let error = result.expect_err("预期事务执行到 SQLite 注入故障");
            assert!(
                error.to_string().contains("test failure"),
                "{operation} 返回了非注入错误: {error}"
            );
        }
    }

    #[test]
    fn barrier_resolution_reopen_preserves_reason_and_scope() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolution.sqlite");
        {
            let c = Connection::open(&path).unwrap();
            let _ = crate::database::schema::init(&c);
            crate::database::migration::migrate(&c).unwrap();
            resolution_source(&c);
            resolve_verified(&c).unwrap();
            insert(&c, "source-b", Some("source"), 1300);
            c.execute("UPDATE codex_actions SET state = 'unknown', compat_outstanding = 1 WHERE action_id = 'source-b'", []).unwrap();
            insert(&c, "target-b", Some("b"), 1400);
            mint_bypass_grant_conn(&c, "target-b", THREAD, 1500).unwrap();
            reserve_with_barrier_takeover_conn(
                &c,
                &resolution_scope(),
                "source-b",
                "target-b",
                1,
                ControlRoute::DesktopIpc,
                2000,
            )
            .unwrap();
        }
        let c = Connection::open(&path).unwrap();
        assert_eq!(resolution_count(&c, "verified_complete"), 1);
        assert_eq!(resolution_count(&c, "explicit_takeover"), 1);
        resolve_verified(&c).unwrap();
        assert_eq!(
            resolution_count(&c, "verified_complete"),
            1,
            "重开后重放保持幂等"
        );
        let scope: (String, String, i64) = c.query_row("SELECT source_action_id, target_action_id, grant_attempt FROM codex_barrier_resolutions WHERE reason = 'explicit_takeover'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(scope, ("source-b".into(), "target-b".into(), 1));
        let target_before = get_row(&c, "target-b").unwrap().unwrap();
        let grant_before = grant_attempt_and_consumed(&c, "target-b");
        let audit_before = reserved_audit_count(&c, "target-b");
        assert_eq!(target_before.state, ActionState::Reserved);
        assert_eq!(grant_before, (1, Some(2000)));
        assert_eq!(audit_before, 1);
        assert!(!reserve_with_barrier_takeover_conn(
            &c,
            &resolution_scope(),
            "source-b",
            "target-b",
            1,
            ControlRoute::DesktopIpc,
            2100,
        )
        .unwrap());
        let target_after = get_row(&c, "target-b").unwrap().unwrap();
        assert_eq!(target_after.state, target_before.state);
        assert_eq!(target_after.route, target_before.route);
        assert_eq!(target_after.queued_text, target_before.queued_text);
        assert_eq!(grant_attempt_and_consumed(&c, "target-b"), grant_before);
        assert_eq!(reserved_audit_count(&c, "target-b"), audit_before);
        assert_eq!(resolution_count(&c, "explicit_takeover"), 1);
    }

    #[test]
    fn barrier_resolution_restart_recovery_cannot_revive_verified_fence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.sqlite");
        {
            let c = Connection::open(&path).unwrap();
            let _ = crate::database::schema::init(&c);
            crate::database::migration::migrate(&c).unwrap();
            insert(&c, "source-a", Some("source"), 1000);
            assert!(reserve_conn(&c, "source-a", ControlRoute::DesktopIpc, 1100).unwrap());
            assert!(resolve_verified(&c).unwrap());
            let source = get_row(&c, "source-a").unwrap().unwrap();
            assert_eq!(source.state, ActionState::Reserved);
            assert!(!source.compat_outstanding);
            assert_eq!(resolution_count(&c, "verified_complete"), 1);
        }
        let c = Connection::open(&path).unwrap();
        assert_eq!(recover_reserved_conn(&c, 3000).unwrap(), 1);
        assert!(resolve_verified(&c).unwrap(), "同一完成证据重放应保持幂等");
        let source = get_row(&c, "source-a").unwrap().unwrap();
        assert_eq!(source.state, ActionState::Unknown);
        assert_eq!(resolution_count(&c, "verified_complete"), 1);
        assert!(!source.compat_outstanding, "启动恢复不得复活已核销屏障");
    }

    #[test]
    fn barrier_resolution_migration_does_not_infer_completion() {
        let c = mem();
        insert(&c, "legacy", None, 1);
        c.execute("UPDATE codex_actions SET state = 'unknown', compat_outstanding = 0 WHERE action_id = 'legacy'", []).unwrap();
        c.execute_batch("DROP TABLE IF EXISTS codex_barrier_resolutions;")
            .unwrap();
        crate::database::migration::migrate(&c).unwrap();
        assert_eq!(resolution_count(&c, "verified_complete"), 0);
        let row = get_row(&c, "legacy").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Unknown);
        assert!(!row.compat_outstanding);
    }

    /// 相同毫秒仍按 seq 排序（FIFO 按 seq 不按时间戳）
    #[test]
    fn identical_timestamps_order_by_seq() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        insert(&c, "b", Some("乙"), 1000); // 同一毫秒
        insert(&c, "c", Some("丙"), 1000);
        let queued = queued_for_thread_conn(&c, THREAD).unwrap();
        let ids: Vec<&str> = queued.iter().map(|r| r.action_id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "c"], "同毫秒按 seq 升序");
        assert_eq!(
            next_queued_conn(&c, THREAD, false)
                .unwrap()
                .unwrap()
                .action_id,
            "a"
        );
    }

    /// reserve CAS + 审计起始行同事务；重复 reserve 失败。
    /// 【旧 `reserve_handoff_cas_semantics` 的 handoff 段随 S2 兜底臂删除】——旧断言
    /// 「NotSent 可 CAS 交接 reserved+desktop_ipc→reserved+headless_compat（恰好一次）」
    /// 编码的是已废除的「Desktop 自动转 headless」契约（设计 §1.4）；新契约 = NotSent
    /// 直接终态落账（route 保持 desktop_ipc），交接语义不复存在。暂停/越队授权的
    /// 持久语义由下方 `queue_pause_and_bypass_grant_semantics` 接管。
    #[test]
    fn reserve_cas_semantics() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        assert!(reserve_conn(&c, "a", ControlRoute::DesktopIpc, 2000).unwrap());
        assert!(
            !reserve_conn(&c, "a", ControlRoute::DesktopIpc, 2001).unwrap(),
            "CAS 只成功一次"
        );
        let row = get_row(&c, "a").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Reserved);
        assert_eq!(row.route, ControlRoute::DesktopIpc);
        assert_eq!(row.queued_text, None, "派发后清正文");
        assert_eq!(
            row.frozen_text.as_deref(),
            Some("甲"),
            "C03：reserve 同语句冻结原文（回队失败可恢复）"
        );
        assert!(
            row.zero_write_at.is_none(),
            "reserve 本身不产生零写证据（证据只来自 writer 裁决）"
        );
        // 审计起始行落库
        let audits = super::super::write_audit::recent_conn(&c, 10);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "codex_send");
        assert_eq!(audits[0].result, "reserved");
    }

    /// C03（I3）：reserve 之后回队持久事务失败 → 进程重启：凭**持久零写证据**
    /// 恢复原 B（原文 + 原 FIFO 位置），C 不得越队；无零写证据的 reserved 行
    /// 保持既有 unknown 屏障语义（可能已写出，绝不自动重发）。
    #[test]
    fn zero_write_evidence_restores_original_item_after_restart() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        insert(&conn, "b", Some("乙原文"), 1000);
        insert(&conn, "c", Some("丙原文"), 1001);
        assert!(reserve_conn(&conn, "b", ControlRoute::DesktopIpc, 2000).unwrap());
        // writer 证实零写（例如 front_budget_exhausted）；回队 UPDATE 随后失败。
        assert!(mark_zero_write_conn(&conn, "b", "front_budget_exhausted", 2100).unwrap());
        // 回队事务失败模拟：不执行 requeue，直接「进程消失」。
        let reserved = get_row(&conn, "b").unwrap().unwrap();
        assert_eq!(reserved.state, ActionState::Reserved);
        assert_eq!(reserved.frozen_text.as_deref(), Some("乙原文"));
        assert!(reserved.zero_write_at.is_some());

        // 重启：recover_reserved 必须凭持久证据恢复 B，而不是转 unknown。
        assert_eq!(recover_reserved_conn(&conn, 3000).unwrap(), 1);
        let b = get_row(&conn, "b").unwrap().unwrap();
        assert_eq!(b.state, ActionState::Queued, "B 必须恢复为待发");
        assert_eq!(b.queued_text.as_deref(), Some("乙原文"), "原文恢复");
        assert!(b.frozen_text.is_none(), "恢复成功后释放冻结副本");
        assert!(b.zero_write_at.is_none(), "恢复成功后清零写证据");
        assert!(b.receipt.is_none(), "恢复项不得携带终态回执");
        assert_eq!(
            next_queued_conn(&conn, THREAD, false)
                .unwrap()
                .unwrap()
                .action_id,
            "b",
            "B 必须回到原 FIFO 队首（seq 不变），C 不得越队"
        );
        assert_eq!(
            get_row(&conn, "c").unwrap().unwrap().state,
            ActionState::Queued
        );
    }

    /// C03（同一 Hub 运行期闭环）：超龄清扫必须把「零写恢复事务已提交」与
    /// 「普通 unknown 收敛」分成两条结果——调度器只允许前者解除内存旧占位。
    #[test]
    fn stale_sweep_separates_zero_write_restore_from_unknown_convergence() {
        let c = mem();
        insert(&c, "restore", Some("乙"), 1000);
        insert(&c, "blocked", Some("丙"), 1001);
        assert!(reserve_conn(&c, "restore", ControlRoute::DesktopIpc, 1002).unwrap());
        assert!(mark_zero_write_conn(&c, "restore", "front_budget_exhausted", 1003).unwrap());
        assert!(reserve_conn(&c, "blocked", ControlRoute::DesktopIpc, 1004).unwrap());

        let swept = mark_stale_reserved_unknown_conn(&c, 60_000, 200_000).unwrap();
        assert_eq!(
            swept
                .restored
                .iter()
                .map(|(a, _)| a.as_str())
                .collect::<Vec<_>>(),
            vec!["restore"],
            "零写恢复事务提交项必须单独列出（旧占位解除的唯一持久证据）"
        );
        assert_eq!(
            swept
                .converged_unknown
                .iter()
                .map(|(a, _)| a.as_str())
                .collect::<Vec<_>>(),
            vec!["blocked"],
            "无零写证据的 reserved 只能收敛 unknown，不得冒充恢复"
        );
        let restored = get_row(&c, "restore").unwrap().unwrap();
        assert_eq!(restored.state, ActionState::Queued);
        assert!(restored.zero_write_at.is_none());
        let blocked = get_row(&c, "blocked").unwrap().unwrap();
        assert_eq!(blocked.state, ActionState::Unknown);
        assert!(blocked.zero_write_at.is_none());
    }

    /// C03：**无持久零写证据**的 reserved 行（证据只在内存、进程已退出）恢复后
    /// 仍为 unknown + 保守屏障，冻结载荷保留供人工核对，绝不自动重发。
    #[test]
    fn restart_without_persisted_zero_write_keeps_unknown_barrier() {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        insert(&conn, "b", Some("乙原文"), 1000);
        assert!(reserve_conn(&conn, "b", ControlRoute::DesktopIpc, 2000).unwrap());
        assert_eq!(recover_reserved_conn(&conn, 3000).unwrap(), 1);
        let b = get_row(&conn, "b").unwrap().unwrap();
        assert_eq!(b.state, ActionState::Unknown);
        assert!(b.compat_outstanding, "未知结果必须保留保守屏障");
        assert!(b.receipt.is_some());
        assert_eq!(
            b.frozen_text.as_deref(),
            Some("乙原文"),
            "未知行的冻结原文保留（人工核对证据），但不得自动回队"
        );
        assert_eq!(
            next_queued_conn(&conn, THREAD, false).unwrap(),
            None,
            "unknown 行不得进入待发队列"
        );
    }

    /// C03：零写证据在册但**缺冻结原文**（升级前 reserve / 数据损坏）→ 保守转
    /// unknown + 屏障，绝不拿任何现存草稿补旧动作。
    #[test]
    fn zero_write_without_frozen_text_does_not_auto_restore() {
        let c = mem();
        insert(&c, "b", Some("乙"), 1000);
        assert!(reserve_conn(&c, "b", ControlRoute::DesktopIpc, 2000).unwrap());
        // 模拟升级前 reserve：无冻结副本。
        c.execute(
            "UPDATE codex_actions SET frozen_text = NULL WHERE action_id = 'b'",
            [],
        )
        .unwrap();
        assert!(mark_zero_write_conn(&c, "b", "front_budget_exhausted", 2100).unwrap());
        assert_eq!(recover_reserved_conn(&c, 3000).unwrap(), 1);
        let b = get_row(&c, "b").unwrap().unwrap();
        assert_eq!(b.state, ActionState::Unknown);
        assert!(b.compat_outstanding);
        assert_eq!(b.queued_text, None);
    }

    /// C03：回队成功（requeue_after_busy）是**唯一**释放冻结载荷的持久事务——
    /// 成功后 frozen/zero_write 列均清；CAS 失败（已离队）则原样保留。
    #[test]
    fn requeue_success_releases_frozen_payload_only_on_commit() {
        let c = mem();
        insert(&c, "b", Some("乙"), 1000);
        assert!(reserve_conn(&c, "b", ControlRoute::DesktopIpc, 2000).unwrap());
        assert!(mark_zero_write_conn(&c, "b", "busy_before_write", 2100).unwrap());
        assert!(requeue_after_busy_conn(&c, "b", "乙", true, 2200).unwrap());
        let b = get_row(&c, "b").unwrap().unwrap();
        assert_eq!(b.state, ActionState::Queued);
        assert_eq!(b.queued_text.as_deref(), Some("乙"));
        assert!(b.frozen_text.is_none());
        assert!(b.zero_write_at.is_none());

        // CAS 失败（行已不在 reserved）：不返回成功，原行不受影响。
        assert!(!requeue_after_busy_conn(&c, "b", "乙", true, 2300).unwrap());
        assert_eq!(
            get_row(&c, "b").unwrap().unwrap().state,
            ActionState::Queued
        );
    }

    /// C03：mark_zero_write 只作用于仍 reserved 的行（终态/已离队行不得被写入
    /// 证据，避免把「已回队」误标成「零写待恢复」）。
    #[test]
    fn mark_zero_write_only_targets_reserved() {
        let c = mem();
        insert(&c, "b", Some("乙"), 1000);
        assert!(!mark_zero_write_conn(&c, "b", "front_budget_exhausted", 1100).unwrap());
        assert!(reserve_conn(&c, "b", ControlRoute::DesktopIpc, 2000).unwrap());
        assert!(mark_zero_write_conn(&c, "b", "front_budget_exhausted", 2100).unwrap());
        let receipt = ActionReceipt {
            action_id: "b".into(),
            delivery: Delivery::Accepted,
            route: ControlRoute::DesktopIpc,
            turn_id: Some("t".into()),
            envelope_id: None,
            reason_code: None,
        };
        finish_with_turn_barrier_conn(&c, &receipt, Some("t"), 2200).unwrap();
        assert!(
            !mark_zero_write_conn(&c, "b", "late", 2300).unwrap(),
            "终态行不得再被标零写证据"
        );
    }

    /// S2 持久暂停与一次性越队授权的账本语义：
    /// - 暂停幂等（首次时间/原因保留），解除唯一，按 thread 隔离；
    /// - 授权绑定 (action, thread)：跨 thread / 重复消费 → false；消费后行保留。
    #[test]
    fn queue_pause_and_bypass_grant_semantics() {
        let c = mem();
        // 暂停：幂等，首次信息保留
        assert!(
            set_queue_pause_conn(&c, THREAD, "interrupt_accepted", "tok-1", None, 1000).unwrap()
        );
        assert!(
            !set_queue_pause_conn(&c, THREAD, "interrupt_accepted", "tok-1", None, 2000).unwrap()
        );
        assert_eq!(
            queue_pause_conn(&c, THREAD).unwrap(),
            Some((1000, "interrupt_accepted".into(), Some("tok-1".into()))),
            "重复打断不覆盖首次暂停"
        );
        // thread 隔离：另一 thread 未暂停
        assert_eq!(queue_pause_conn(&c, "other-thread").unwrap(), None);
        // 定向解除：唯一出口；重复解除 false
        assert!(clear_queue_pause_owned_conn(&c, THREAD, "tok-1").unwrap());
        assert!(!clear_queue_pause_owned_conn(&c, THREAD, "tok-1").unwrap());
        assert_eq!(queue_pause_conn(&c, THREAD).unwrap(), None);

        // 授权：绑定 (action, thread) 恰好消费一次
        create_bypass_grant_conn(&c, "act-1", THREAD, 3000).unwrap();
        // 同 action 重复建授权幂等（不复活已消费授权由 CAS 保证）
        create_bypass_grant_conn(&c, "act-1", THREAD, 3001).unwrap();
        assert!(
            !consume_bypass_grant_conn(&c, "act-1", "other-thread", 3100).unwrap(),
            "授权跨 thread 无效"
        );
        assert!(
            !consume_bypass_grant_conn(&c, "act-2", THREAD, 3101).unwrap(),
            "授权跨 action 无效"
        );
        assert!(
            consume_bypass_grant_conn(&c, "act-1", THREAD, 3102).unwrap(),
            "恰好消费一次"
        );
        assert!(
            !consume_bypass_grant_conn(&c, "act-1", THREAD, 3103).unwrap(),
            "重复消费拒绝"
        );
    }

    /// R06：优先处理授权的「尝试」铸造（幂等 CAS）——无行建 attempt 1；未消费行
    /// 不动（同一次授权重放不清消费位、不加代际）；已消费行重铸为下一 attempt
    ///（代际 +1、清 consumed_at、换 thread 时改绑）；跨 action 永不互借。
    #[test]
    fn mint_bypass_grant_attempt_cas_semantics() {
        let c = mem();
        // 无行 → attempt 1（未消费）；重复铸造未消费行 = 不动
        mint_bypass_grant_conn(&c, "act-1", THREAD, 1000).unwrap();
        mint_bypass_grant_conn(&c, "act-1", THREAD, 1001).unwrap();
        let (attempt, consumed) = grant_attempt_and_consumed(&c, "act-1");
        assert_eq!(
            (attempt, consumed.is_some()),
            (1, false),
            "未消费行铸造不动"
        );
        // 消费后：create（越队发送路径语义）不再复活；mint 重铸为 attempt 2
        assert!(consume_bypass_grant_conn(&c, "act-1", THREAD, 1100).unwrap());
        create_bypass_grant_conn(&c, "act-1", THREAD, 1101).unwrap();
        assert!(
            !consume_bypass_grant_conn(&c, "act-1", THREAD, 1102).unwrap(),
            "create 不复活已消费授权（越队发送路径语义不变）"
        );
        mint_bypass_grant_conn(&c, "act-1", THREAD, 1200).unwrap();
        let (attempt, consumed) = grant_attempt_and_consumed(&c, "act-1");
        assert_eq!(
            (attempt, consumed.is_none()),
            (2, true),
            "已消费行重铸为下一 attempt（清消费位）"
        );
        assert!(consume_bypass_grant_conn(&c, "act-1", THREAD, 1201).unwrap());
        // 重铸到 attempt 3 后，在未消费态重复铸造：代际不进、消费位不清
        mint_bypass_grant_conn(&c, "act-1", THREAD, 1300).unwrap();
        let (attempt, _) = grant_attempt_and_consumed(&c, "act-1");
        assert_eq!(attempt, 3);
        mint_bypass_grant_conn(&c, "act-1", THREAD, 1301).unwrap();
        let (attempt, consumed) = grant_attempt_and_consumed(&c, "act-1");
        assert_eq!(
            (attempt, consumed.is_none()),
            (3, true),
            "未消费态重复铸造：代际不进、消费位不清"
        );
        // 跨 action 永不互借：act-2 铸造是自己的 attempt 1，与 act-1 无关
        mint_bypass_grant_conn(&c, "act-2", THREAD, 1400).unwrap();
        let (attempt, _) = grant_attempt_and_consumed(&c, "act-2");
        assert_eq!(attempt, 1, "授权按 action 隔离（旧 attempt 不外借）");
        // 未消费行跨 thread 铸造 = 不动（在飞授权不被重绑）；消费后再跨 thread
        // 重铸才改绑，且消费 CAS 仍按 thread 核对
        mint_bypass_grant_conn(&c, "act-2", "other-thread", 1450).unwrap();
        let (attempt, consumed) = grant_attempt_and_consumed(&c, "act-2");
        assert_eq!(
            (attempt, consumed.is_none()),
            (1, true),
            "未消费授权不受跨 thread 铸造影响"
        );
        assert!(consume_bypass_grant_conn(&c, "act-2", THREAD, 1451).unwrap());
        mint_bypass_grant_conn(&c, "act-2", "other-thread", 1500).unwrap();
        assert!(
            !consume_bypass_grant_conn(&c, "act-2", THREAD, 1501).unwrap(),
            "重铸改绑后旧 thread 消费失败"
        );
        assert!(
            consume_bypass_grant_conn(&c, "act-2", "other-thread", 1502).unwrap(),
            "重铸改绑后新 thread 恰好消费一次"
        );
    }

    /// R06 测试辅助：直读授权行的 attempt 代际与消费位。
    fn grant_attempt_and_consumed(c: &Connection, action_id: &str) -> (i64, Option<i64>) {
        c.query_row(
            "SELECT attempt, consumed_at FROM codex_bypass_grant WHERE action_id = ?1",
            [action_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    /// C02（R05 残留收口）：停止尝试占有状态机——Fresh→Claimed→Unknown 升级 /
    /// Claimed→Released 释放→再占有；占有清残留 reason；行不在账 = 占有失败；
    /// C02 前旧行（state NULL + reason 非 NULL）兼容识别为 Unknown。
    #[test]
    fn stop_attempt_state_machine_semantics() {
        use StopAttemptPhase::{Claimed, Fresh, Released, Unknown};
        let c = mem();
        // 无行 = Fresh（未占有）；行在账但未占有也是 Fresh
        assert_eq!(stop_attempt_phase_conn(&c, "act-x").unwrap(), Fresh);
        insert(&c, "act-x", Some("丙"), 1000);
        assert_eq!(stop_attempt_phase_conn(&c, "act-x").unwrap(), Fresh);
        // 占有：Fresh → Claimed，并清掉残留（此时本无 reason）
        assert!(claim_stop_attempt_conn(&c, "act-x", 1500).unwrap());
        assert_eq!(stop_attempt_phase_conn(&c, "act-x").unwrap(), Claimed);
        // 占有不可重入（重放/并发第二请求不得覆盖活跃占有）
        assert!(
            !claim_stop_attempt_conn(&c, "act-x", 1600).unwrap(),
            "活跃占有不可被二次占有"
        );
        // 结果未知升级：Claimed → Unknown(reason)（R05 语义：重放按记录返回）
        assert!(resolve_stop_attempt_unknown_conn(&c, "act-x", "stop_timeout", 2000).unwrap());
        assert_eq!(
            stop_attempt_phase_conn(&c, "act-x").unwrap(),
            Unknown("stop_timeout".into())
        );
        // C02 前旧行兼容：state 为 NULL + reason 非 NULL = Unknown（重放不发停止帧）
        c.execute(
            "UPDATE codex_actions SET stop_attempt_state = NULL, stop_attempt_reason = 'stop_rpc_timeout' \
             WHERE action_id = 'act-x'",
            [],
        )
        .unwrap();
        assert_eq!(
            stop_attempt_phase_conn(&c, "act-x").unwrap(),
            Unknown("stop_rpc_timeout".into()),
            "旧库形态兼容识别为 Unknown"
        );
        // 旧行未知记录不可被占有覆盖（重放保护对老数据不放宽）
        assert!(
            !claim_stop_attempt_conn(&c, "act-x", 2100).unwrap(),
            "旧行未知记录不可占有"
        );
        // 释放：Claimed → Released（清 reason）；行不在账 = 占有失败零写入
        c.execute(
            "UPDATE codex_actions SET stop_attempt_state = 'claimed' WHERE action_id = 'act-x'",
            [],
        )
        .unwrap();
        assert!(release_stop_attempt_conn(&c, "act-x", 2200).unwrap());
        assert_eq!(
            stop_attempt_phase_conn(&c, "act-x").unwrap(),
            Released,
            "首写前明确零投递 → 释放（允许显式新尝试）"
        );
        assert!(
            !release_stop_attempt_conn(&c, "act-gone", 2300).unwrap(),
            "行不在账 = 零写入"
        );
        // 释放后再占有：新尝试获得干净占有行（旧 reason 不滞留）
        c.execute(
            "UPDATE codex_actions SET stop_attempt_reason = 'stale' WHERE action_id = 'act-x'",
            [],
        )
        .unwrap();
        assert!(claim_stop_attempt_conn(&c, "act-x", 2400).unwrap());
        assert_eq!(
            stop_attempt_phase_conn(&c, "act-x").unwrap(),
            Claimed,
            "再占有 = 新尝试开始"
        );
        assert_eq!(
            stop_attempt_phase_reason(&c, "act-x"),
            None,
            "占有行不携带上一次的残留 reason"
        );
    }

    /// C02 测试辅助：直读占有行的 reason 列（验证占有清理）。
    fn stop_attempt_phase_reason(c: &Connection, action_id: &str) -> Option<String> {
        c.query_row(
            "SELECT stop_attempt_reason FROM codex_actions WHERE action_id = ?1",
            [action_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap()
    }

    /// 终审 R3 + 复审 R-T2：暂停行**按 token 多行共存**——每次打断落自己的行；
    /// 撤回只清**本次 token 拥有**的行（他人 token 行 / 老库 NULL 行不动）；
    /// 「暂停中 = EXISTS 任意行」（读取取最早行，首次时间/原因保留）；
    /// 显式 resume 在服务层绑定用户核对的 token，不使用无身份删除。
    #[test]
    fn queue_pause_token_ownership_on_withdraw() {
        let c = mem();
        // A 打断（token A）落自己的行；B 再次打断（token B）**也落自己的行**
        //（R-T2：不再因单行主键冲突而寄居在 A 的行上——B 的保护自己持有）
        assert!(
            set_queue_pause_conn(&c, THREAD, "interrupt_pending", "tok-A", None, 1000).unwrap()
        );
        assert!(
            set_queue_pause_conn(&c, THREAD, "interrupt_pending", "tok-B", None, 1100).unwrap()
        );
        // 同 token 重放幂等（不新写）
        assert!(
            !set_queue_pause_conn(&c, THREAD, "interrupt_pending", "tok-B", None, 1200).unwrap()
        );
        // 读取 = EXISTS 任意行，取**最早行**（首次时间与原因保留）
        assert_eq!(
            queue_pause_conn(&c, THREAD).unwrap(),
            Some((1000, "interrupt_pending".into(), Some("tok-A".into()))),
            "多行共存读最早行"
        );
        // B 零投递撤回（token B）→ 只清 B 自己的行，A 的暂停存活
        assert!(clear_queue_pause_owned_conn(&c, THREAD, "tok-B").unwrap());
        assert!(
            queue_pause_conn(&c, THREAD).unwrap().is_some(),
            "B 撤回后 A 暂停仍在（R-T2：B 受理不再依赖 A 的行）"
        );
        // A 自己撤回（token A）→ 清除，回到未暂停
        assert!(clear_queue_pause_owned_conn(&c, THREAD, "tok-A").unwrap());
        assert!(queue_pause_conn(&c, THREAD).unwrap().is_none());
        // 老库 NULL 行（无归属）与 token 行共存；NULL 行不被 clear_owned 清除
        c.execute(
            "INSERT INTO codex_queue_pause (thread_id, paused_at, pause_reason) \
 VALUES (?1, 2000, 'legacy')",
            [THREAD],
        )
        .unwrap();
        assert!(
            set_queue_pause_conn(&c, THREAD, "interrupt_pending", "tok-C", None, 2100).unwrap()
        );
        assert_eq!(
            queue_pause_conn(&c, THREAD).unwrap(),
            Some((2000, "legacy".into(), None)),
            "NULL 行与 token 行共存，读最早（legacy 2000 < tok-C 2100）"
        );
        assert!(!clear_queue_pause_owned_conn(&c, THREAD, "tok-x").unwrap());
        assert!(clear_queue_pause_owned_conn(&c, THREAD, "tok-C").unwrap());
        assert!(
            queue_pause_conn(&c, THREAD).unwrap().is_some(),
            "NULL 行保留（无身份的 resume 同样不得误删）"
        );
    }

    /// P3（2026-10-30）：stop_pause_rows 只列**停止类**暂停行（含各自绑定的
    /// pause_turn_id；NULL token 旧行排除在外），按 paused_at 升序；非停止类行
    /// 不进清单。settle 的自动解除据此逐行核对并定向清除。
    #[test]
    fn stop_pause_rows_lists_only_stop_class_with_turn_binding() {
        let c = mem();
        set_queue_pause_conn(
            &c,
            THREAD,
            "interrupt_pending",
            "tok-1",
            Some("t-live"),
            1000,
        )
        .unwrap();
        set_queue_pause_conn(&c, THREAD, "cancel_pending", "tok-2", None, 1100).unwrap();
        set_queue_pause_conn(&c, THREAD, "user_hold", "tok-3", Some("t-other"), 1200).unwrap();
        // 旧行：无 token（无法定向清除）→ 不进清单
        c.execute(
            "INSERT INTO codex_queue_pause (thread_id, paused_at, pause_reason) \
             VALUES (?1, 900, 'legacy')",
            [THREAD],
        )
        .unwrap();
        let rows = stop_pause_rows_conn(&c, THREAD).unwrap();
        assert_eq!(
            rows,
            vec![
                (Some("tok-1".into()), Some("t-live".into())),
                (Some("tok-2".into()), None),
            ],
            "只列停止类且带 token 的行，升序；turn 绑定如实携带"
        );
        // 其他 thread 的停止行不串扰
        set_queue_pause_conn(
            &c,
            "other-thread",
            "interrupt_pending",
            "tok-x",
            Some("t-x"),
            1300,
        )
        .unwrap();
        assert_eq!(stop_pause_rows_conn(&c, THREAD).unwrap().len(), 2);
    }

    /// P2（2026-10-30）：set_native_wire_evidence 只补空（幂等），绝不覆盖既有
    /// wire hash / rollout 证据（compat bridge 的原子登记不可被 native 补录冲掉）。
    #[test]
    fn native_wire_evidence_fills_only_when_absent() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        set_native_wire_evidence_conn(&c, "a", "hash-1", 2000).unwrap();
        assert_eq!(
            get_row(&c, "a")
                .unwrap()
                .unwrap()
                .compat_wire_hash
                .as_deref(),
            Some("hash-1")
        );
        // 已有 wire hash → 不覆盖
        set_native_wire_evidence_conn(&c, "a", "hash-2", 3000).unwrap();
        assert_eq!(
            get_row(&c, "a")
                .unwrap()
                .unwrap()
                .compat_wire_hash
                .as_deref(),
            Some("hash-1"),
            "幂等：已登记的核对证据不被覆盖"
        );
        // rollout 证据与 wire hash 独立：补录不动 rollout 列
        set_compat_evidence_conn(&c, "a", Some("/rollout/path"), Some(42), None, 4000).unwrap();
        let row = get_row(&c, "a").unwrap().unwrap();
        assert_eq!(row.compat_rollout_path.as_deref(), Some("/rollout/path"));
        assert_eq!(row.compat_rollout_baseline, Some(42));
    }

    /// S3 迟到证据归账 CAS：reserved/unknown → 真实终态**恰好一次**；已终态不覆盖
    /// （同一证据只收敛一次）；accepted 绑 Turn 屏障、rejected 清屏障；人工解除过
    /// 的行不回置屏障（单调性）。
    #[test]
    fn finish_late_result_cas_semantics() {
        let c = mem();
        // reserved → accepted（迟到 accepted，绑 Turn）
        insert(&c, "a", Some("甲"), 1000);
        reserve_conn(&c, "a", ControlRoute::DesktopIpc, 2000).unwrap();
        let late_ok = ActionReceipt {
            action_id: "a".into(),
            delivery: Delivery::Accepted,
            route: ControlRoute::DesktopIpc,
            turn_id: Some("turn-late".into()),
            envelope_id: Some("env-late".into()),
            reason_code: Some("late_result".into()),
        };
        assert!(finish_late_result_conn(&c, &late_ok, 9000).unwrap());
        let row = get_row(&c, "a").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Accepted);
        assert_eq!(row.compat_turn_id.as_deref(), Some("turn-late"));
        assert!(row.compat_outstanding, "accepted 绑定 Turn 屏障");
        // 已终态：第二次迟到证据不再覆盖（只收敛一次）
        assert!(
            !finish_late_result_conn(&c, &late_ok, 9001).unwrap(),
            "同一证据只收敛一次"
        );
        // unknown → rejected（迟到拒绝，清屏障）
        insert(&c, "b", Some("乙"), 1000);
        reserve_conn(&c, "b", ControlRoute::DesktopIpc, 2000).unwrap();
        let unk = ActionReceipt {
            action_id: "b".into(),
            delivery: Delivery::UnknownDelivery,
            route: ControlRoute::DesktopIpc,
            turn_id: None,
            envelope_id: Some("env-unk".into()),
            reason_code: Some("timeout".into()),
        };
        // 生产路径：Unknown 经 finish_with_turn_barrier 存保守屏障（C1.3）
        finish_with_turn_barrier_conn(&c, &unk, None, 3000).unwrap();
        assert!(
            get_row(&c, "b").unwrap().unwrap().compat_outstanding,
            "unknown 存保守屏障"
        );
        let late_rej = ActionReceipt {
            action_id: "b".into(),
            delivery: Delivery::Rejected,
            route: ControlRoute::DesktopIpc,
            turn_id: None,
            envelope_id: Some("env-unk".into()),
            reason_code: Some("late_result".into()),
        };
        assert!(finish_late_result_conn(&c, &late_rej, 9100).unwrap());
        let row = get_row(&c, "b").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Rejected);
        assert!(!row.compat_outstanding, "迟到拒绝无 Turn，清屏障");
        // cancelled 不被迟到证据改写
        insert(&c, "d", Some("丁"), 1000);
        assert!(retract_conn(&c, "d", "dev-1", 1500).unwrap());
        assert!(
            !finish_late_result_conn(&c, &late_ok, 9200).unwrap(),
            "撤回（用户意志）不被迟到证据覆盖"
        );
    }

    /// finish 状态映射；NotSent 同事务清 fence；非 reserved 重复 finish = Conflict
    #[test]
    fn finish_maps_delivery_and_not_sent_clears_fence() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        reserve_conn(&c, "a", ControlRoute::DesktopIpc, 2000).unwrap();
        // 直接收纳动作在册 fence（S2 起兜底 bridge 已删——fence 的在册写点只剩
        // Turn 顺序绑定与测试直写；reconcile 语义不变）
        set_compat_fence_conn(&c, "a", Some("m1"), Some("t1"), 2200).unwrap();
        set_compat_evidence_conn(&c, "a", Some("/tmp/r.jsonl"), Some(10), Some("wh"), 2300)
            .unwrap();
        assert!(has_compat_fence_conn(&c, THREAD).unwrap());

        let receipt = ActionReceipt {
            action_id: "a".into(),
            delivery: Delivery::NotSent,
            route: ControlRoute::HeadlessCompat,
            turn_id: None,
            envelope_id: None,
            reason_code: Some("cli_missing".into()),
        };
        finish_conn(&c, &receipt, 3000).unwrap();
        let row = get_row(&c, "a").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Rejected, "NotSent 落 rejected");
        assert_eq!(
            row.receipt.unwrap().delivery,
            Delivery::NotSent,
            "回执保留 NotSent 语义"
        );
        assert!(
            !has_compat_fence_conn(&c, THREAD).unwrap(),
            "NotSent 同事务清 fence"
        );

        // 非 reserved 重复 finish：Conflict，不改行（仅 reserved 可落账）
        let again = ActionReceipt {
            action_id: "a".into(),
            delivery: Delivery::Accepted,
            route: ControlRoute::HeadlessCompat,
            turn_id: None,
            envelope_id: None,
            reason_code: None,
        };
        let before = get_row(&c, "a").unwrap().unwrap();
        assert!(
            finish_conn(&c, &again, 4000).is_err(),
            "重复 finish = Conflict"
        );
        let after = get_row(&c, "a").unwrap().unwrap();
        assert_eq!(before.state, after.state);
    }

    /// recover_reserved：reserved→unknown（绝不回 queued），queued 保持可发
    #[test]
    fn recover_reserved_marks_unknown_keeps_queued() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        insert(&c, "b", Some("乙"), 1001);
        reserve_conn(&c, "a", ControlRoute::DesktopIpc, 2000).unwrap();
        assert_eq!(recover_reserved_conn(&c, 3000).unwrap(), 1);
        let a = get_row(&c, "a").unwrap().unwrap();
        assert_eq!(a.state, ActionState::Unknown);
        assert_eq!(
            a.receipt.unwrap().reason_code.as_deref(),
            Some("process_restart")
        );
        let b = get_row(&c, "b").unwrap().unwrap();
        assert_eq!(b.state, ActionState::Queued, "queued 不受恢复影响");
        assert_eq!(b.queued_text.as_deref(), Some("乙"), "queued 保留原文");
        // 二次恢复：无 reserved，0 条
        assert_eq!(recover_reserved_conn(&c, 3100).unwrap(), 0);
    }

    /// R9 复审 P3：清扫臂的四个过滤维度 + 龄界——只收敛「超龄的 reserved/desktop_ipc/
    /// send/无屏障」行，绝不误伤在飞（新）、兼容路由、屏障在册、交互与非 send 行
    #[test]
    fn stale_reserved_sweep_filters_dimension_and_age() {
        let c = mem();
        let insert_of_kind = |id: &str, kind: &str, now: i64| -> ActionRow {
            insert_action_conn(
                &c,
                id,
                "dev-1",
                "iPhone",
                THREAD,
                kind,
                None,
                None,
                "hash",
                Some("x"),
                "cm-1",
                now,
            )
            .unwrap()
        };
        // ① 超龄 reserved/desktop_ipc/send：被收敛为 unknown + 审计
        //（时间线：cutoff = 61_000 - 60_000 = 1_000，updated_at ≤ 1_000 才收敛）
        insert(&c, "old-send", Some("甲"), 100);
        reserve_conn(&c, "old-send", ControlRoute::DesktopIpc, 200).unwrap();
        // ② 新（龄界内）reserved：在飞派发，不误伤
        insert(&c, "fresh-send", Some("乙"), 1000);
        reserve_conn(&c, "fresh-send", ControlRoute::DesktopIpc, 60_500).unwrap();
        // ③ 兼容路由 reserved：屏障语义，不归本清扫
        insert(&c, "compat-route", Some("丙"), 100);
        reserve_conn(&c, "compat-route", ControlRoute::HeadlessCompat, 200).unwrap();
        // ④ 屏障在册（A Turn 绑定复用槽位）：不清扫
        insert(&c, "barrier-row", Some("丁"), 100);
        reserve_conn(&c, "barrier-row", ControlRoute::DesktopIpc, 200).unwrap();
        set_compat_dispatch_barrier_conn(
            &c,
            "barrier-row",
            None,
            Some("turn-9"),
            None,
            None,
            None,
            300,
        )
        .unwrap();
        // ⑤ 非 send 行（交互动作）：不在普通消息清扫范围
        insert_of_kind("respond-row", "user_input", 100);
        reserve_conn(&c, "respond-row", ControlRoute::DesktopIpc, 200).unwrap();
        // ⑥ queued：任何情况不受影响
        insert(&c, "queued-row", Some("戊"), 1000);

        let swept = mark_stale_reserved_unknown_conn(&c, 60_000, 61_000).unwrap();
        assert_eq!(
            swept.action_rows().count(),
            1,
            "只收敛超龄 reserved/desktop_ipc/send：{swept:?}"
        );
        assert!(
            swept.restored.is_empty(),
            "无零写证据不得走恢复臂：{swept:?}"
        );
        assert_eq!(swept.converged_unknown[0].0, "old-send");

        let old = get_row(&c, "old-send").unwrap().unwrap();
        assert_eq!(old.state, ActionState::Unknown);
        assert_eq!(
            old.receipt.unwrap().reason_code.as_deref(),
            Some("aborted_dispatch_unknown")
        );
        for id in ["fresh-send", "compat-route", "barrier-row", "respond-row"] {
            assert_eq!(
                get_row(&c, id).unwrap().unwrap().state,
                ActionState::Reserved,
                "{id} 不得被误清扫"
            );
        }
        assert_eq!(
            get_row(&c, "queued-row").unwrap().unwrap().state,
            ActionState::Queued
        );
        // 超龄行上应有 unknown 审计（system 落账，诚实不虚称完成）
        let audits = crate::database::dao::write_audit::recent_conn(&c, 50);
        assert!(
            audits
                .iter()
                .any(|a| a.action == "codex_send" && a.result.contains("aborted_dispatch_unknown")),
            "清扫必须留审计"
        );
        // 二次清扫：无超龄残留，0 条
        assert_eq!(
            mark_stale_reserved_unknown_conn(&c, 60_000, 62_000)
                .unwrap()
                .action_rows()
                .count(),
            0
        );
    }

    /// retract：CAS queued→cancelled + 清正文 + 审计；reserved/其他设备不可撤；墓碑保留
    #[test]
    fn retract_cas_tombstone_and_audit() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        reserve_conn(&c, "a", ControlRoute::DesktopIpc, 2000).unwrap();
        assert!(
            !retract_conn(&c, "a", "dev-1", 3000).unwrap(),
            "reserved 不可撤"
        );
        assert!(
            !retract_conn(&c, "a", "dev-9", 3000).unwrap(),
            "他人设备不可撤"
        );

        insert(&c, "b", Some("乙"), 1001);
        assert!(retract_conn(&c, "b", "dev-1", 3000).unwrap());
        assert!(
            !retract_conn(&c, "b", "dev-1", 3001).unwrap(),
            "重复撤回 false"
        );
        let b = get_row(&c, "b").unwrap().unwrap();
        assert_eq!(b.state, ActionState::Cancelled);
        assert_eq!(b.queued_text, None, "清正文");
        assert_eq!(b.action_id, "b", "墓碑保留");
        let audits = super::super::write_audit::recent_conn(&c, 10);
        assert!(audits
            .iter()
            .any(|x| x.action == "retract" && x.result == "cancelled"));
    }

    /// clear fence 终态守卫：queued/reserved → 拒；终态 → 允许；无行幂等
    #[test]
    fn clear_fence_requires_terminal_state() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        set_compat_fence_conn(&c, "a", Some("m"), Some("t"), 1100).unwrap();
        assert!(
            !clear_compat_fence_conn(&c, "a", 1200).unwrap(),
            "queued 不可清"
        );
        reserve_conn(&c, "a", ControlRoute::DesktopIpc, 2000).unwrap();
        assert!(
            !clear_compat_fence_conn(&c, "a", 2100).unwrap(),
            "reserved 不可清"
        );
        let receipt = ActionReceipt {
            action_id: "a".into(),
            delivery: Delivery::UnknownDelivery,
            route: ControlRoute::DesktopIpc,
            turn_id: None,
            envelope_id: None,
            reason_code: None,
        };
        finish_conn(&c, &receipt, 3000).unwrap();
        assert!(
            has_compat_fence_conn(&c, THREAD).unwrap(),
            "Accepted/Unknown finish 不动 fence"
        );
        clear_compat_fence_conn(&c, "a", 3100).unwrap();
        assert!(!has_compat_fence_conn(&c, THREAD).unwrap());
        // 无行幂等
        clear_compat_fence_conn(&c, "no-such", 3200).unwrap();
    }

    /// fences 读取：字段随 fence 持久保存（证据列回读一致）
    #[test]
    fn fences_roundtrip_evidence_fields() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        set_compat_fence_conn(&c, "a", Some("msg-7"), Some("turn-7"), 1100).unwrap();
        set_compat_evidence_conn(
            &c,
            "a",
            Some("/tmp/r.jsonl"),
            Some(4096),
            Some("deadbeef"),
            1200,
        )
        .unwrap();
        let fences = compat_fences_conn(&c, THREAD).unwrap();
        assert_eq!(fences.len(), 1);
        assert_eq!(fences[0].action_id, "a");
        assert_eq!(fences[0].queued_message_id.as_deref(), Some("msg-7"));
        assert_eq!(fences[0].turn_id.as_deref(), Some("turn-7"));
        assert_eq!(fences[0].rollout_path.as_deref(), Some("/tmp/r.jsonl"));
        assert_eq!(fences[0].rollout_baseline, Some(4096));
        assert_eq!(fences[0].wire_hash.as_deref(), Some("deadbeef"));
    }

    /// R6.1：next_queued/queued_for_thread 只收 kind='send'——交互行（user_input）
    /// 残留 queued 不被调度查询取走。
    #[test]
    fn dequeue_queries_only_take_send_rows() {
        let c = mem();
        // 交互行在先（seq 更小）：register→reserve 之间 / 审计回滚后的残留形态
        insert_action_conn(
            &c,
            "i-1",
            "dev-1",
            "iPhone",
            THREAD,
            "user_input",
            Some("n:7"),
            Some("t"),
            "h",
            None,
            "cm-i",
            1000,
        )
        .unwrap();
        insert(&c, "s-1", Some("甲"), 1001);
        let head = next_queued_conn(&c, THREAD, false).unwrap().unwrap();
        assert_eq!(head.action_id, "s-1", "队首跳过交互行");
        let ids: Vec<String> = queued_for_thread_conn(&c, THREAD)
            .unwrap()
            .iter()
            .map(|r| r.action_id.clone())
            .collect();
        assert_eq!(ids, vec!["s-1"], "队列列表只含普通消息");
    }

    /// P2-3（复审）：fence 摘要三态——accepted+turnId（自动对账）/ accepted 缺
    /// turnId 或 unknown（保守无自动恢复）/ compat 路由，派生判据逐态钉死。
    #[test]
    fn outstanding_fence_summary_distinguishes_native_states() {
        let c = mem();
        insert(&c, "n-ok", Some("甲"), 1000);
        reserve_conn(&c, "n-ok", ControlRoute::DesktopIpc, 2000).unwrap();
        set_compat_dispatch_barrier_conn(
            &c,
            "n-ok",
            Some("m1"),
            Some("t-ok"),
            Some("/tmp/r.jsonl"),
            Some(64),
            Some("wh"),
            2100,
        )
        .unwrap();
        finish_conn(
            &c,
            &ActionReceipt {
                action_id: "n-ok".into(),
                delivery: Delivery::Accepted,
                route: ControlRoute::DesktopIpc,
                turn_id: Some("t-ok".into()),
                envelope_id: None,
                reason_code: None,
            },
            3000,
        )
        .unwrap();
        // unknown + 无 turnId（重启恢复/Unknown 落账形态：reserved 超龄收敛 +
        // 保守屏障同事务写入）
        insert(&c, "n-unk", Some("乙"), 1100);
        reserve_conn(&c, "n-unk", ControlRoute::DesktopIpc, 2100).unwrap();
        mark_stale_reserved_unknown_conn(&c, 1000, 5000).unwrap();
        // compat 路由 fence
        insert(&c, "c-1", Some("丙"), 1200);
        reserve_conn(&c, "c-1", ControlRoute::HeadlessCompat, 2200).unwrap();
        set_compat_dispatch_barrier_conn(
            &c,
            "c-1",
            Some("m2"),
            None,
            Some("/tmp/r.jsonl"),
            Some(64),
            Some("wh"),
            2300,
        )
        .unwrap();

        let mut rows = outstanding_fence_summary_conn(&c, THREAD).unwrap();
        rows.sort();
        assert_eq!(
            rows,
            vec![
                ("desktop_ipc".into(), "accepted".into(), true),
                ("desktop_ipc".into(), "unknown".into(), false),
                ("headless_compat".into(), "reserved".into(), false),
            ],
            "三态摘要逐行命中（native pending / native unknown / compat）"
        );
        // 派生判据（与 codex_ipc 派生同序）：unknown/缺 turnId 优先于 accepted+turnId
        let native_unknown = rows
            .iter()
            .any(|(r, s, tid)| r == "desktop_ipc" && (*s != "accepted" || !*tid));
        let native_pending = rows
            .iter()
            .any(|(r, s, tid)| r == "desktop_ipc" && s == "accepted" && *tid);
        assert!(native_unknown && native_pending);
        assert!(
            native_unknown,
            "并存时 Unknown 优先展示（无自动恢复路径，不得承诺自动继续）"
        );
    }

    /// 在册原生屏障的绑定 turnId（2026-10-21 打断端点的 `expectedTurnId` 安全阀
    /// 来源）：取 seq 最大的 accepted+turnId 行；兼容路由 / 无 turnId / 非在册 → None。
    #[test]
    fn outstanding_native_turn_id_picks_latest_bound_turn() {
        let c = mem();
        assert_eq!(
            outstanding_native_turn_id_conn(&c, THREAD).unwrap(),
            None,
            "无在册屏障 → None（调用方据此不带 expectedTurnId）"
        );
        finish_with_barrier(&c, "old", Delivery::Accepted, Some("t-old"), 1000);
        finish_with_barrier(&c, "new", Delivery::Accepted, Some("t-new"), 2000);
        assert_eq!(
            outstanding_native_turn_id_conn(&c, THREAD)
                .unwrap()
                .as_deref(),
            Some("t-new"),
            "取 seq 最大的在册原生屏障（最新派发的那个回合）"
        );
        // 兼容路由的屏障不在此列（打断只针对 desktop_ipc 的原生回合）
        let c2 = mem();
        insert(&c2, "compat", Some("乙"), 1000);
        reserve_conn(&c2, "compat", ControlRoute::HeadlessCompat, 1100).unwrap();
        set_compat_dispatch_barrier_conn(
            &c2,
            "compat",
            Some("m1"),
            None,
            Some("/tmp/r.jsonl"),
            Some(64),
            Some("wh"),
            1200,
        )
        .unwrap();
        assert_eq!(
            outstanding_native_turn_id_conn(&c2, THREAD).unwrap(),
            None,
            "兼容屏障不提供原生 turnId"
        );
    }

    /// R9.1：原子派发屏障单语句写全 fence+证据；pending-work / turn-binding 枚举。
    #[test]
    fn atomic_barrier_and_pending_work_enumeration() {
        let c = mem();
        insert(&c, "a", Some("甲"), 1000);
        assert!(
            !threads_with_pending_work_conn(&c).unwrap().is_empty(),
            "queued send 即待发工作"
        );
        assert!(thread_has_pending_work_conn(&c, THREAD).unwrap());
        reserve_conn(&c, "a", ControlRoute::DesktopIpc, 2000).unwrap();
        // reserved 后无 queued：无屏障 → 无待发工作
        assert!(!thread_has_pending_work_conn(&c, THREAD).unwrap());
        // 原子屏障：fence+证据一条 UPDATE
        set_compat_dispatch_barrier_conn(
            &c,
            "a",
            Some("m1"),
            None,
            Some("/tmp/r.jsonl"),
            Some(64),
            Some("wh"),
            2100,
        )
        .unwrap();
        let row = get_row(&c, "a").unwrap().unwrap();
        assert!(row.compat_outstanding);
        assert_eq!(row.compat_message_id.as_deref(), Some("m1"));
        assert_eq!(row.compat_rollout_baseline, Some(64));
        assert!(
            thread_has_pending_work_conn(&c, THREAD).unwrap(),
            "屏障在册即待发工作"
        );
        // 派发屏障 ≠ Turn 绑定（route=desktop_ipc 且 accepted 才算）
        assert!(turn_binding_rows_conn(&c).unwrap().is_empty());
        let receipt = ActionReceipt {
            action_id: "a".into(),
            delivery: Delivery::Accepted,
            route: ControlRoute::DesktopIpc,
            turn_id: Some("t-1".into()),
            envelope_id: None,
            reason_code: None,
        };
        finish_conn(&c, &receipt, 3000).unwrap();
        // Accepted 不清屏障（Turn 未证完成）→ 仍待发工作；route/状态合turn绑定形
        assert!(thread_has_pending_work_conn(&c, THREAD).unwrap());
        // 2026-10-17 复审 C1/C4：accepted（desktop_ipc）+ 屏障在册 = **保守 Turn
        // 绑定**（缺 turnId 也算——未知/缺身份的保守限制重启后同样保留）
        let bindings = turn_binding_rows_conn(&c).unwrap();
        assert_eq!(
            bindings.len(),
            1,
            "accepted+屏障即保守 Turn 绑定（缺 turnId 也算）"
        );
        assert_eq!(bindings[0].action_id, "a");
        assert!(bindings[0].compat_turn_id.is_none());
        // 绑定 turn id（复用 compat_turn_id 槽位）→ 同一行补上身份
        set_compat_dispatch_barrier_conn(
            &c,
            "a",
            Some("m1"),
            Some("t-1"),
            Some("/tmp/r.jsonl"),
            Some(64),
            Some("wh"),
            3100,
        )
        .unwrap();
        let bindings = turn_binding_rows_conn(&c).unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].action_id, "a");
        assert_eq!(bindings[0].compat_turn_id.as_deref(), Some("t-1"));
        // 清屏障后不再枚举
        clear_compat_fence_conn(&c, "a", 3200).unwrap();
        assert!(turn_binding_rows_conn(&c).unwrap().is_empty());
        assert!(!thread_has_pending_work_conn(&c, THREAD).unwrap());
        assert!(threads_with_pending_work_conn(&c).unwrap().is_empty());
    }

    /// 造「屏障在册终态行」：register→reserve→finish_with_turn_barrier（Unknown 无
    /// turnId = 保守屏障；Accepted 带 turnId = Turn 绑定）。返回落账前回执。
    fn finish_with_barrier(
        conn: &Connection,
        action_id: &str,
        delivery: Delivery,
        turn_id: Option<&str>,
        now: i64,
    ) {
        insert(conn, action_id, Some("甲"), now);
        reserve_conn(conn, action_id, ControlRoute::DesktopIpc, now + 1).unwrap();
        finish_with_turn_barrier_conn(
            conn,
            &ActionReceipt {
                action_id: action_id.to_string(),
                delivery,
                route: ControlRoute::DesktopIpc,
                turn_id: turn_id.map(str::to_string),
                envelope_id: None,
                reason_code: None,
            },
            turn_id,
            now + 2,
        )
        .unwrap();
    }

    fn audit_count_of(conn: &Connection, action: &str) -> usize {
        super::super::write_audit::recent_conn(conn, 100)
            .iter()
            .filter(|a| a.action == action)
            .count()
    }

    /// force-release CAS：unknown/accepted+屏障可解；queued/reserved/无屏障 409 形态；
    /// 属主隔离；幂等（第二次 AlreadyReleased 零重复审计）；解除落时间戳标记。
    #[test]
    fn force_release_barrier_cas_idempotent_and_owner_scoped() {
        let c = mem();
        // ① unknown+保守屏障（成因①②③的终态）：解除成功 + 审计
        finish_with_barrier(&c, "u-1", Delivery::UnknownDelivery, None, 1000);
        assert!(has_compat_fence_conn(&c, THREAD).unwrap());
        match force_release_barrier_conn(&c, "u-1", "dev-1", 5000).unwrap() {
            ForceReleaseRow::Released(row) => {
                assert!(!row.compat_outstanding, "屏障已清");
                assert_eq!(row.barrier_force_released_at, Some(5000), "解除标记在册");
            }
            other => panic!("unknown+屏障应 Released：{other:?}"),
        }
        assert!(!has_compat_fence_conn(&c, THREAD).unwrap());
        assert_eq!(audit_count_of(&c, "force_continue"), 1, "解除写一条审计");

        // ② 幂等：重复调用 AlreadyReleased，当前状态返回、零重复审计
        match force_release_barrier_conn(&c, "u-1", "dev-1", 6000).unwrap() {
            ForceReleaseRow::AlreadyReleased(row) => {
                assert!(!row.compat_outstanding);
                assert_eq!(
                    row.barrier_force_released_at,
                    Some(5000),
                    "首次解除时间戳不被覆盖"
                );
            }
            other => panic!("重复调用应 AlreadyReleased：{other:?}"),
        }
        assert_eq!(audit_count_of(&c, "force_continue"), 1, "绝不重复写审计");

        // ③ 非属主设备 → NotFound（不给存在性预言机）
        assert!(matches!(
            force_release_barrier_conn(&c, "u-1", "dev-9", 6001).unwrap(),
            ForceReleaseRow::NotFound
        ));
        // 不存在的 action → NotFound
        assert!(matches!(
            force_release_barrier_conn(&c, "no-such", "dev-1", 6002).unwrap(),
            ForceReleaseRow::NotFound
        ));

        // ④ queued → NotEligible（应走既有撤回）
        insert(&c, "q-1", Some("乙"), 1001);
        assert!(matches!(
            force_release_barrier_conn(&c, "q-1", "dev-1", 6003).unwrap(),
            ForceReleaseRow::NotEligible(_)
        ));

        // ⑤ reserved+屏障（compat 在飞 fence）→ NotEligible（在飞行有自动路径）
        insert(&c, "r-1", Some("丙"), 1002);
        reserve_conn(&c, "r-1", ControlRoute::HeadlessCompat, 1003).unwrap();
        set_compat_dispatch_barrier_conn(
            &c,
            "r-1",
            None,
            None,
            Some("/p"),
            Some(1),
            Some("w"),
            1004,
        )
        .unwrap();
        assert!(matches!(
            force_release_barrier_conn(&c, "r-1", "dev-1", 6004).unwrap(),
            ForceReleaseRow::NotEligible(_)
        ));
        assert!(
            has_compat_fence_conn(&c, THREAD).unwrap(),
            "在飞行屏障不被人工解除触碰"
        );

        // ⑥ accepted+turnId 绑定屏障（native_turn_pending）：显式覆盖允许解除
        finish_with_barrier(&c, "a-ok", Delivery::Accepted, Some("t-1"), 1100);
        assert!(matches!(
            force_release_barrier_conn(&c, "a-ok", "dev-1", 6100).unwrap(),
            ForceReleaseRow::Released(_)
        ));
        let a_ok = get_row(&c, "a-ok").unwrap().unwrap();
        assert!(!a_ok.compat_outstanding, "accepted 绑定屏障同样可显式解除");
    }

    /// 单调性：解除后所有置屏障写点（set_compat_fence / set_compat_dispatch_barrier /
    /// mark_stale 清扫 / 启动恢复）不得把 compat_outstanding 置回 1。
    #[test]
    fn force_release_monotonic_no_rebarrier() {
        let c = mem();
        finish_with_barrier(&c, "u-1", Delivery::UnknownDelivery, None, 1000);
        assert!(matches!(
            force_release_barrier_conn(&c, "u-1", "dev-1", 5000).unwrap(),
            ForceReleaseRow::Released(_)
        ));
        // ① bind_turn 补绑（set_compat_fence）不再回置屏障
        set_compat_fence_conn(&c, "u-1", Some("m"), Some("t"), 5100).unwrap();
        assert!(
            !has_compat_fence_conn(&c, THREAD).unwrap(),
            "解除后 set_fence 不回置"
        );
        // ② 原子派发屏障写点同样被守卫
        set_compat_dispatch_barrier_conn(
            &c,
            "u-1",
            Some("m"),
            Some("t"),
            Some("/p"),
            Some(1),
            Some("w"),
            5200,
        )
        .unwrap();
        assert!(
            !has_compat_fence_conn(&c, THREAD).unwrap(),
            "解除后派发屏障不回置"
        );
        // ③ 启动恢复/超龄清扫（只触 reserved）不复活终态行的屏障
        recover_reserved_conn(&c, 5300).unwrap();
        mark_stale_reserved_unknown_conn(&c, 0, 5400).unwrap();
        assert!(
            !has_compat_fence_conn(&c, THREAD).unwrap(),
            "恢复/清扫不回置屏障"
        );
        // 证据列一并清理（核对钥匙不再可用）
        let row = get_row(&c, "u-1").unwrap().unwrap();
        assert!(row.compat_message_id.is_none() && row.compat_wire_hash.is_none());
        // 对照组：未解除过的行，set_fence 正常置 1（守卫不误伤）
        insert(&c, "keep", Some("乙"), 1200);
        set_compat_fence_conn(&c, "keep", Some("m2"), None, 5150).unwrap();
        assert!(get_row(&c, "keep").unwrap().unwrap().compat_outstanding);
    }

    /// barrier_action_ids：在册屏障动作清单（seq 序），解除后退出清单。
    #[test]
    fn barrier_action_ids_track_outstanding_fences() {
        let c = mem();
        assert!(barrier_action_ids_conn(&c, THREAD).unwrap().is_empty());
        finish_with_barrier(&c, "u-1", Delivery::UnknownDelivery, None, 1000);
        finish_with_barrier(&c, "u-2", Delivery::UnknownDelivery, None, 1050);
        assert_eq!(
            barrier_action_ids_conn(&c, THREAD).unwrap(),
            vec!["u-1".to_string(), "u-2".to_string()],
            "seq 序列出全部在册屏障"
        );
        force_release_barrier_conn(&c, "u-1", "dev-1", 5000).unwrap();
        assert_eq!(
            barrier_action_ids_conn(&c, THREAD).unwrap(),
            vec!["u-2".to_string()],
            "解除后退出清单"
        );
    }

    // =====================================================
    // PR #165 复审三项修复
    // =====================================================
    /// 指定 thread 的 send 行登记（多 thread 夹具用；`insert` 固定本文件 THREAD）。
    fn insert_on(c: &Connection, thread: &str, action_id: &str, text: Option<&str>, now: i64) {
        insert_action_conn(
            c, action_id, "dev-1", "iPhone", thread, "send", None, None, "h", text, "cm-1", now,
        )
        .unwrap();
    }

    /// 混合形态夹具（EXPLAIN 与 UNION 等价性测试共用）：多 thread × 各状态行。
    /// 期望的待发工作 thread 集 = 本文件 THREAD（queued send）+ th-b（accepted+屏障）
    /// + th-d（unknown+屏障）；th-c（仅 cancelled）/ th-e（reserved 无屏障）排除。
    fn mixed_shape_fixture(c: &Connection) -> Vec<String> {
        // THREAD：queued 普通消息（计入）+ queued 交互行（R6.1：不计入）
        insert(c, "t-send", Some("甲"), 1000);
        insert_action_conn(
            c,
            "t-input",
            "dev-1",
            "iPhone",
            THREAD,
            "user_input",
            Some("n:1"),
            Some("tok"),
            "h",
            None,
            "cm-i",
            1001,
        )
        .unwrap();
        // th-b：accepted + 屏障在册
        insert_on(c, "th-b", "b-acc", Some("x"), 1100);
        reserve_conn(c, "b-acc", ControlRoute::DesktopIpc, 1101).unwrap();
        finish_with_turn_barrier_conn(
            c,
            &ActionReceipt {
                action_id: "b-acc".into(),
                delivery: Delivery::Accepted,
                route: ControlRoute::DesktopIpc,
                turn_id: Some("tb-1".into()),
                envelope_id: None,
                reason_code: None,
            },
            Some("tb-1"),
            1102,
        )
        .unwrap();
        // th-c：仅 cancelled（排除）
        insert_on(c, "th-c", "c-1", Some("x"), 1200);
        retract_conn(c, "c-1", "dev-1", 1201).unwrap();
        // th-d：unknown + 保守屏障（计入）
        insert_on(c, "th-d", "d-1", Some("x"), 1300);
        reserve_conn(c, "d-1", ControlRoute::DesktopIpc, 1301).unwrap();
        finish_with_turn_barrier_conn(
            c,
            &ActionReceipt {
                action_id: "d-1".into(),
                delivery: Delivery::UnknownDelivery,
                route: ControlRoute::DesktopIpc,
                turn_id: None,
                envelope_id: None,
                reason_code: None,
            },
            None,
            1302,
        )
        .unwrap();
        // th-e：reserved 在飞（无屏障，排除）
        insert_on(c, "th-e", "e-1", Some("x"), 1400);
        reserve_conn(c, "e-1", ControlRoute::DesktopIpc, 1401).unwrap();
        vec![THREAD.to_string(), "th-b".to_string(), "th-d".to_string()]
    }

    fn query_thread_ids(c: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = c.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    /// UNION 改写语义等价（PR #165 事项②）：新 SQL_PENDING_WORK 与旧 OR 形态
    ///（DISTINCT + ORDER BY）在混合形态夹具上逐行一致。
    #[test]
    fn pending_work_union_equivalent_to_legacy_or() {
        let c = mem();
        let expected = mixed_shape_fixture(&c);
        let new_ids = query_thread_ids(&c, SQL_PENDING_WORK);
        let legacy = "SELECT DISTINCT thread_id FROM codex_actions \
 WHERE compat_outstanding = 1 \
 OR (state = 'queued' AND kind = 'send') \
 ORDER BY thread_id ASC";
        let legacy_ids = query_thread_ids(&c, legacy);
        assert_eq!(new_ids, expected, "新 UNION 结果与期望形态一致");
        assert_eq!(new_ids, legacy_ids, "UNION 改写与旧 OR 形态逐行等价");
    }

    /// EXPLAIN QUERY PLAN 回归（PR #165 事项②）：三个周期查询必须走 partial index，
    /// 绝不允许裸表扫描（`SCAN codex_actions` 不带 USING 后缀 = 全表扫）。
    /// 实证结论（SQLite 3.50）：OR 形态谓词不认 partial index（仍全表扫）→ 对账枚举
    /// 已改写 UNION；Turn 绑定经 (route,state,seq) 列序拿到 SEARCH；墓碑化候选走
    /// updated_at 范围 SEEK + LIMIT 早停。
    #[test]
    fn pending_work_and_binding_queries_use_partial_indexes() {
        let c = mem();
        mixed_shape_fixture(&c);
        let plan = |sql: &str| -> Vec<String> {
            let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(3)).unwrap();
            rows.map(|r| r.unwrap()).collect()
        };
        // 裸表扫描判定：detail 恰为 "SCAN codex_actions"（带 USING 的 partial index
        // 扫描只触索引内收集的「关心的行」，正是本改造的目标形态）
        let no_bare_table_scan = |p: &[String]| {
            assert!(
                !p.iter().any(|d| d == "SCAN codex_actions"),
                "出现全表扫描: {p:?}"
            );
        };

        // ① 对账枚举（UNION 两分支各自走对应 partial index）
        let p = plan(SQL_PENDING_WORK);
        no_bare_table_scan(&p);
        assert!(
            p.iter()
                .any(|d| d.contains("idx_codex_actions_compat_outstanding")),
            "屏障分支未走 partial index: {p:?}"
        );
        assert!(
            p.iter()
                .any(|d| d.contains("idx_codex_actions_queued_send")),
            "queued 分支未走 partial index: {p:?}"
        );

        // ② Turn 绑定枚举：SEARCH USING INDEX（(route,state,seq) 列序）——
        // 钉真实查询全文（COLS 全列投影），列集变化导致计划漂移时本测试必须红
        let p = plan(&turn_binding_sql());
        no_bare_table_scan(&p);
        assert!(
            p.iter()
                .any(|d| { d.contains("idx_codex_actions_turn_binding") && d.contains("SEARCH") }),
            "Turn 绑定未走 SEARCH + partial index: {p:?}"
        );

        // ③ 墓碑化候选：updated_at 范围 SEEK（LIMIT 早停）。（候选 SQL 带 ? 占位符
        //——计划与绑定值无关，EXPLAIN 处用字面量替位）
        let p = plan(
            &SQL_TOMBSTONE_CANDIDATES
                .replace("?1", "123")
                .replace("?2", "500"),
        );
        no_bare_table_scan(&p);
        assert!(
            p.iter()
                .any(|d| d.contains("idx_codex_actions_terminal_retention")),
            "墓碑化候选未走 partial index: {p:?}"
        );
    }

    /// 墓碑化行为（PR #165 事项②）：超期**无屏障终态行**重载荷置 NULL、行保留、
    /// 状态/载荷指纹列保全；新行、unknown 行（含无屏障形态）、屏障在册行、非终态行
    /// 一律不动；updated_at 刷新使重复跑幂等收敛（0 增量）；LIMIT 分批安全。
    /// 墓碑清理必须**保住候选档位标记**，否则手机把 observed 显示成正式送达。
    ///
    /// 复审 Critical-5：`desktop_uia_observed` 与协议级 `accepted` 共用
    /// `Delivery::Accepted`，唯一区分是 receipt.reasonCode；清空 receipt 后必须
    /// 有第二处持久证据。
    #[test]
    fn tombstone_preserves_uia_observed_evidence_mark_only() {
        const DAY: i64 = 86_400_000;
        let c = mem();
        let t0 = 1_000_000i64;
        let now = t0 + 40 * DAY;
        // UIA observed 终态行
        insert(&c, "uia-obs", Some("甲"), t0);
        c.execute(
            "UPDATE codex_actions SET state='accepted', route='desktop_uia',              receipt_json='{\"delivery\":\"accepted\",\"route\":\"desktop_uia\",\"reasonCode\":\"desktop_uia_observed\"}'              WHERE action_id='uia-obs'",
            [],
        )
        .unwrap();
        // 对照：UIA 的**普通** accepted（无候选标记）——标记不得凭空出现
        insert(&c, "uia-plain", Some("乙"), t0);
        c.execute(
            "UPDATE codex_actions SET state='accepted', route='desktop_uia',              receipt_json='{\"delivery\":\"accepted\",\"route\":\"desktop_uia\"}'              WHERE action_id='uia-plain'",
            [],
        )
        .unwrap();
        // 对照：非 UIA 行即使 reasonCode 文本撞车也不打标
        insert(&c, "ipc-obs", Some("丙"), t0);
        c.execute(
            "UPDATE codex_actions SET state='accepted', route='desktop_ipc',              receipt_json='{\"delivery\":\"accepted\",\"reasonCode\":\"desktop_uia_observed\"}'              WHERE action_id='ipc-obs'",
            [],
        )
        .unwrap();

        let swept = tombstone_expired_terminal_conn(&c, 30 * DAY, now, 500).unwrap();
        assert_eq!(swept, 3, "三行都超期");

        let wire = |id: &str| -> Option<String> {
            c.query_row(
                &format!("SELECT compat_wire_hash FROM codex_actions WHERE action_id = '{id}'"),
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            wire("uia-obs").as_deref(),
            Some("uia_evidence:observed"),
            "候选档位必须比 receipt 活得更久"
        );
        assert_eq!(wire("uia-plain"), None, "普通 accepted 不得被打标");
        assert_eq!(wire("ipc-obs"), None, "非 UIA 路由不得被打标");
        // receipt 仍然清空（不靠 receipt 承载档位）。
        for id in ["uia-obs", "uia-plain", "ipc-obs"] {
            let row = get_row(&c, id).unwrap().unwrap();
            assert!(row.receipt.is_none(), "{id} receipt 已清");
            assert_eq!(state_to_str(row.state), "accepted");
        }
    }

    #[test]
    fn tombstone_expired_terminal_tombstones_old_terminal_rows_only() {
        const DAY: i64 = 86_400_000;
        const RETENTION: i64 = 30 * DAY;
        let c = mem();
        let t0 = 1_000_000i64;
        let now = t0 + 40 * DAY;
        // ① 超期 accepted（屏障释放后）：墓碑化目标
        insert(&c, "old-acc", Some("甲"), t0);
        reserve_conn(&c, "old-acc", ControlRoute::DesktopIpc, t0 + 1).unwrap();
        finish_with_turn_barrier_conn(
            &c,
            &ActionReceipt {
                action_id: "old-acc".into(),
                delivery: Delivery::Accepted,
                route: ControlRoute::DesktopIpc,
                turn_id: Some("t1".into()),
                envelope_id: None,
                reason_code: None,
            },
            Some("t1"),
            t0 + 2,
        )
        .unwrap();
        clear_compat_fence_conn(&c, "old-acc", t0 + 3).unwrap();
        // ② 超期 rejected：目标
        insert(&c, "old-rej", Some("乙"), t0);
        reserve_conn(&c, "old-rej", ControlRoute::DesktopIpc, t0 + 1).unwrap();
        finish_conn(
            &c,
            &ActionReceipt {
                action_id: "old-rej".into(),
                delivery: Delivery::Rejected,
                route: ControlRoute::DesktopIpc,
                turn_id: None,
                envelope_id: None,
                reason_code: Some("writer_refused".into()),
            },
            t0 + 2,
        )
        .unwrap();
        // ③ 超期 cancelled：目标
        insert(&c, "old-cancel", Some("丙"), t0);
        retract_conn(&c, "old-cancel", "dev-1", t0 + 2).unwrap();
        // ④ 老库直插形态：终态 + 无屏障 + 重载荷列全在（墓碑化必须清干净）
        c.execute(
            "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
 payload_hash, client_message_id, state, route, queued_text, created_at, updated_at, \
 receipt_json, compat_message_id, compat_rollout_path, compat_rollout_baseline, \
 compat_wire_hash) \
 VALUES ('old-raw', 'd', 'n', ?1, 'send', 'h', 'cm', 'accepted', 'none', \
 '机密原文', ?2, ?2, '{\"x\":1}', 'm-1', '/p', 1, 'wh')",
            [THREAD, &t0.to_string()],
        )
        .unwrap();
        // ⑤ 保留期内 accepted：不动
        insert(&c, "new-acc", Some("丁"), now - DAY);
        reserve_conn(&c, "new-acc", ControlRoute::DesktopIpc, now - DAY + 1).unwrap();
        finish_conn(
            &c,
            &ActionReceipt {
                action_id: "new-acc".into(),
                delivery: Delivery::Accepted,
                route: ControlRoute::DesktopIpc,
                turn_id: None,
                envelope_id: None,
                reason_code: None,
            },
            now - DAY + 2,
        )
        .unwrap();
        // ⑥ unknown + 屏障：**永不**清理
        finish_with_barrier(&c, "old-unk-barrier", Delivery::UnknownDelivery, None, t0);
        // ⑦ unknown 无屏障（交互动作形态）：state 豁免，不动
        insert_action_conn(
            &c,
            "old-unk-nobarrier",
            "dev-1",
            "iPhone",
            THREAD,
            "user_input",
            Some("n:9"),
            Some("tok"),
            "h",
            None,
            "cm-i",
            t0,
        )
        .unwrap();
        reserve_conn(&c, "old-unk-nobarrier", ControlRoute::DesktopIpc, t0 + 1).unwrap();
        finish_conn(
            &c,
            &ActionReceipt {
                action_id: "old-unk-nobarrier".into(),
                delivery: Delivery::UnknownDelivery,
                route: ControlRoute::DesktopIpc,
                turn_id: None,
                envelope_id: None,
                reason_code: Some("aborted".into()),
            },
            t0 + 2,
        )
        .unwrap();
        // ⑧ accepted + 屏障在册（Turn 绑定依据）：屏障豁免，不动
        finish_with_barrier(&c, "old-acc-barrier", Delivery::Accepted, Some("t3"), t0);
        // ⑨ queued 非终态：不动（原文保留）
        insert(&c, "old-queued", Some("排队原文"), t0);

        let swept = tombstone_expired_terminal_conn(&c, RETENTION, now, 500).unwrap();
        assert_eq!(swept, 4, "恰好墓碑化 4 个目标行（old-acc/rej/cancel/raw）");

        // 目标行：重载荷清空，行与状态/指纹列保全（重放幂等的全部依据）
        let raw = |id: &str, col: &str| -> Option<String> {
            c.query_row(
                &format!("SELECT {col} FROM codex_actions WHERE action_id = '{id}'"),
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        for (id, want_state) in [
            ("old-acc", "accepted"),
            ("old-rej", "rejected"),
            ("old-cancel", "cancelled"),
        ] {
            let row = get_row(&c, id).unwrap().unwrap();
            assert_eq!(state_to_str(row.state), want_state, "{id} 状态保全");
            assert_eq!(row.receipt, None, "{id} 回执已清");
            assert!(row.compat_message_id.is_none() && row.compat_wire_hash.is_none());
            assert_eq!(
                row.payload_hash, "hash",
                "{id} 载荷指纹保全（重放幂等依据）"
            );
            assert_eq!(row.action_id, id, "{id} 墓碑行保留");
        }
        assert_eq!(raw("old-raw", "queued_text"), None);
        assert_eq!(raw("old-raw", "receipt_json"), None);
        assert_eq!(raw("old-raw", "compat_message_id"), None);
        assert_eq!(raw("old-raw", "compat_rollout_path"), None);
        let baseline: Option<i64> = c
            .query_row(
                "SELECT compat_rollout_baseline FROM codex_actions WHERE action_id = 'old-raw'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(baseline, None, "整数证据列同样清空");
        assert_eq!(raw("old-raw", "compat_wire_hash"), None);
        assert_eq!(
            state_to_str(get_row(&c, "old-raw").unwrap().unwrap().state),
            "accepted"
        );

        // 豁免行：一律原样
        assert!(
            get_row(&c, "new-acc").unwrap().unwrap().receipt.is_some(),
            "保留期内不动"
        );
        assert!(
            get_row(&c, "old-unk-barrier")
                .unwrap()
                .unwrap()
                .receipt
                .is_some(),
            "unknown+屏障永不清理"
        );
        assert!(
            get_row(&c, "old-unk-nobarrier")
                .unwrap()
                .unwrap()
                .receipt
                .is_some(),
            "unknown 无屏障同样豁免（state 判据）"
        );
        assert!(
            get_row(&c, "old-acc-barrier")
                .unwrap()
                .unwrap()
                .receipt
                .is_some(),
            "屏障在册行不动（Turn 绑定依据）"
        );
        assert_eq!(
            get_row(&c, "old-queued").unwrap().unwrap().queued_text,
            Some("排队原文".into()),
            "queued 非终态不动"
        );

        // 幂等收敛：updated_at 已刷新为墓碑时刻 → 同 now 重跑 0 增量
        assert_eq!(
            tombstone_expired_terminal_conn(&c, RETENTION, now, 500).unwrap(),
            0,
            "重复跑安全（0 增量，无写放大）"
        );
        // LIMIT 分批：3 个新目标分两批跑完
        let c2 = mem();
        for id in ["x1", "x2", "x3"] {
            insert(&c2, id, Some("x"), t0);
            retract_conn(&c2, id, "dev-1", t0 + 1).unwrap();
            c2.execute(
                "UPDATE codex_actions SET updated_at = 1000 WHERE action_id = ?1",
                [id],
            )
            .unwrap();
        }
        assert_eq!(
            tombstone_expired_terminal_conn(&c2, RETENTION, now, 2).unwrap(),
            2
        );
        assert_eq!(
            tombstone_expired_terminal_conn(&c2, RETENTION, now, 2).unwrap(),
            1
        );
        assert_eq!(
            tombstone_expired_terminal_conn(&c2, RETENTION, now, 2).unwrap(),
            0
        );
    }

    /// barrier 清单过滤（PR #165 事项③，复审 Minor）：reserved 在飞行（compat 兜底
    /// fence 在册）**不进**人工解除靶向清单（端点会 409）；unknown/accepted 屏障在列。
    #[test]
    fn barrier_action_ids_exclude_reserved_in_flight() {
        let c = mem();
        finish_with_barrier(&c, "u-1", Delivery::UnknownDelivery, None, 1000);
        finish_with_barrier(&c, "a-ok", Delivery::Accepted, Some("t-9"), 1100);
        // reserved 在飞（compat 兜底 fence）：compat_outstanding=1 但有自动落账路径
        insert(&c, "r-fly", Some("丙"), 1200);
        reserve_conn(&c, "r-fly", ControlRoute::HeadlessCompat, 1201).unwrap();
        set_compat_dispatch_barrier_conn(
            &c,
            "r-fly",
            None,
            None,
            Some("/p"),
            Some(1),
            Some("w"),
            1202,
        )
        .unwrap();
        assert_eq!(
            barrier_action_ids_conn(&c, THREAD).unwrap(),
            vec!["u-1".to_string(), "a-ok".to_string()],
            "reserved 在飞行不进清单（与 force-release CAS 谓词一致）"
        );
        // 对照：在飞行屏障确实在册（fence 查询可见），只是不进人工解除清单
        assert!(has_compat_fence_conn(&c, THREAD).unwrap());
    }

    /// S4 人工继续单事务（DAO 层定序红测）：撤销写出权 + 解除屏障 + 唯一后继登记
    /// **同一事务**一致完成——中间态不可见（任一步失败全部回滚）；后继唯一（主键
    /// CAS）；已收敛行不建后继。
    #[test]
    fn manual_resume_atomic_single_successor_and_rollback() {
        use crate::remote::pairing::DeviceStore;
        use crate::services::codex_control::{
            payload_hash, ActionContext, ActionKind, ActionPayload, ActionStore, ManualResume,
            StoreError,
        };
        use crate::services::codex_desktop_ipc::types::ThreadKey;
        use std::sync::{Arc, Mutex};

        let key = || ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD.into(),
        };
        let hash = payload_hash(
            ActionKind::Send,
            &key(),
            None,
            None,
            &ActionPayload::Text("原样正文".into()),
        );
        // 共享连接：store（服务层事务入口）与 DAO 直读同一库
        let shared = Arc::new(Mutex::new(mem()));
        let store = ActionStore::new(DeviceStore::Owned(shared.clone()));

        // 造 unknown+屏障行（真实 payload hash）
        store
            .register(
                &ActionContext {
                    action_id: "old-1".into(),
                    device_id: "dev-1".into(),
                    device_name: "iPhone".into(),
                    kind: ActionKind::Send,
                    key: key(),
                },
                ActionKind::Send,
                None,
                None,
                &hash,
                Some("原样正文"),
            )
            .unwrap();
        assert!(store.reserve("old-1", ControlRoute::DesktopIpc).unwrap());
        {
            let c = shared.lock().unwrap();
            finish_with_turn_barrier_conn(
                &c,
                &ActionReceipt {
                    action_id: "old-1".into(),
                    delivery: Delivery::UnknownDelivery,
                    route: ControlRoute::DesktopIpc,
                    turn_id: None,
                    envelope_id: None,
                    reason_code: Some("wrapup_elapsed".into()),
                },
                None,
                3000,
            )
            .unwrap();
        }

        // 同 ID 异载荷（后继 id 撞既有行的不同载荷）→ Conflict 且**全部回滚**：
        // 原动作行、屏障、撤销标记、后继关联都保持原样（中间态不可见的失败面证明）
        store
            .register(
                &ActionContext {
                    action_id: "dev-collide".into(),
                    device_id: "dev-1".into(),
                    device_name: "iPhone".into(),
                    kind: ActionKind::Send,
                    key: key(),
                },
                ActionKind::Send,
                None,
                None,
                "other-payload-hash",
                Some("别的正文"),
            )
            .unwrap();
        let r = store.manual_resume(
            "old-1",
            "dev-1",
            "iPhone",
            "dev-collide",
            "原样正文",
            Some("m"),
        );
        assert!(matches!(r, Err(StoreError::Conflict)));
        {
            let c = shared.lock().unwrap();
            let old = get_row(&c, "old-1").unwrap().unwrap();
            assert_eq!(old.state, ActionState::Unknown, "回滚：旧动作保持原状态");
            assert!(old.compat_outstanding, "回滚：屏障保持原样");
            assert!(
                !has_write_revoke_conn(&c, "old-1").unwrap(),
                "回滚：无撤销标记"
            );
            assert_eq!(link_count(&c, "old-1"), 0, "回滚：无后继关联");
        }

        // 成功路径：撤销 + 解除 + 唯一后继同事务落地
        let r = store
            .manual_resume("old-1", "dev-1", "iPhone", "succ-1", "原样正文", Some("m"))
            .unwrap();
        assert!(matches!(r, ManualResume::Resumed { .. }));
        {
            let c = shared.lock().unwrap();
            let old = get_row(&c, "old-1").unwrap().unwrap();
            assert_eq!(
                old.state,
                ActionState::Unknown,
                "旧动作保持 Unknown（不改写 NotSent/Cancelled）"
            );
            assert!(
                old.barrier_force_released_at.is_some(),
                "屏障解除标记（单调）"
            );
            assert!(!old.compat_outstanding, "屏障已解除");
            assert_eq!(
                old.receipt.as_ref().unwrap().delivery,
                Delivery::UnknownDelivery,
                "已受理事实/回执不被改写"
            );
            assert!(has_write_revoke_conn(&c, "old-1").unwrap(), "写出权已撤销");
            assert_eq!(link_count(&c, "old-1"), 1);
            let succ = get_row(&c, "succ-1").unwrap().unwrap();
            assert_eq!(succ.state, ActionState::Queued, "后继登记为 queued");
            assert_eq!(succ.payload_hash, hash, "后继载荷 = 原文（服务器权威）");
        }

        // 唯一后继：第二台设备并发/重放 → AlreadyResumed 指向同一后继，不建第二行
        let r2 = store
            .manual_resume("old-1", "dev-2", "iPad", "succ-2", "原样正文", Some("d2"))
            .unwrap();
        match r2 {
            ManualResume::AlreadyResumed {
                successor_action_id,
                ..
            } => {
                assert_eq!(successor_action_id, "succ-1");
            }
            other => panic!("并发/重放必须幂等返回既有后继：{other:?}"),
        }
        {
            let c = shared.lock().unwrap();
            assert_eq!(link_count(&c, "old-1"), 1, "仍只有一个后继关联");
            assert!(
                get_row(&c, "succ-2").unwrap().is_none(),
                "输家的新 actionId 不登记"
            );

            // 已收敛行：返回最新状态、零写入（无关联无后继）
            finish_with_barrier(&c, "old-2", Delivery::UnknownDelivery, None, 5000);
            assert!(finish_late_result_conn(
                &c,
                &ActionReceipt {
                    action_id: "old-2".into(),
                    delivery: Delivery::Accepted,
                    route: ControlRoute::DesktopIpc,
                    turn_id: Some("t-late".into()),
                    envelope_id: None,
                    reason_code: Some("late_result".into()),
                },
                6000
            )
            .unwrap());
        }
        let r3 = store
            .manual_resume("old-2", "dev-1", "iPhone", "succ-3", "原样正文", Some("m"))
            .unwrap();
        assert!(matches!(r3, ManualResume::Converged { .. }));
        {
            let c = shared.lock().unwrap();
            assert_eq!(link_count(&c, "old-2"), 0, "已收敛不建后继");
            assert!(get_row(&c, "succ-3").unwrap().is_none());
        }
    }

    /// 复审 R-T1：两态行 CAS 语义（claim 与 revoke 竞争同一行同列，SQLite 写串行化
    /// 下单语句原子——恰好一方胜出）：
    /// * claim 无行 → 胜出；幂等重取（busy 回队再派发）仍胜出；
    /// * claim-only 行 ≠ 撤销：写出边界 `has_write_revoke` 不误拦；
    /// * claim 先取得 → 人工继续撤销 CAS 0 行 → `WriteRightObtained`（不建后继、
    ///   零写入、旧动作定格不做）；
    /// * 撤销先提交 → claim 必输（老库撤销行同形状：claimed_at NULL + revoked 在场）。
    #[test]
    fn write_right_two_state_claim_cas_semantics() {
        use crate::remote::pairing::DeviceStore;
        use crate::services::codex_control::{
            payload_hash, ActionContext, ActionKind, ActionPayload, ActionStore, ManualResume,
        };
        use crate::services::codex_desktop_ipc::types::{ControlRoute, ThreadKey};
        use std::sync::{Arc, Mutex};

        // —— claim 侧：幂等重取 + claim-only 不算撤销 ——
        let c = mem();
        assert!(
            claim_write_right_conn(&c, "a1", 1000).unwrap(),
            "无行 claim 胜出"
        );
        assert!(
            claim_write_right_conn(&c, "a1", 1001).unwrap(),
            "claim 幂等重取（busy 回队再派发合法）"
        );
        assert!(
            !has_write_revoke_conn(&c, "a1").unwrap(),
            "claim-only 行不是撤销——已取得写右的动作不得被写出边界误拦"
        );
        // 撤销先提交的行（人工继续胜出 / 老库迁移行同形状）→ claim 必输
        c.execute(
            "INSERT INTO codex_write_revoke (action_id, revoked_at, reason) VALUES ('a2', 900, 'm')",
            [],
        )
        .unwrap();
        assert!(
            !claim_write_right_conn(&c, "a2", 1000).unwrap(),
            "撤销在场 → claim 0 行（撤销胜出定格）"
        );

        // —— 撤销侧（经真实 manual_resume 事务）：claim 先取得 → 撤销必输不建后继 ——
        let shared = Arc::new(Mutex::new(mem()));
        let store = ActionStore::new(DeviceStore::Owned(shared.clone()));
        let key = || ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD.into(),
        };
        let hash = payload_hash(
            ActionKind::Send,
            &key(),
            None,
            None,
            &ActionPayload::Text("原样正文".into()),
        );
        store
            .register(
                &ActionContext {
                    action_id: "old-r".into(),
                    device_id: "dev-1".into(),
                    device_name: "iPhone".into(),
                    kind: ActionKind::Send,
                    key: key(),
                },
                ActionKind::Send,
                None,
                None,
                &hash,
                Some("原样正文"),
            )
            .unwrap();
        assert!(store.reserve("old-r", ControlRoute::DesktopIpc).unwrap());
        // writer 先取得写右（真实 claim 路径）
        {
            let c = shared.lock().unwrap();
            assert!(claim_write_right_conn(&c, "old-r", 2000).unwrap());
        }
        let r = store
            .manual_resume("old-r", "dev-1", "iPhone", "succ-r", "原样正文", Some("m"))
            .unwrap();
        assert!(
            matches!(r, ManualResume::WriteRightObtained { .. }),
            "claim 先取得 → 撤销 CAS 0 行 → WriteRightObtained：{r:?}"
        );
        {
            let c = shared.lock().unwrap();
            assert!(
                get_row(&c, "succ-r").unwrap().is_none(),
                "写右已取得：不建重复后继（设计 §6.2 只收尾取证）"
            );
            assert_eq!(link_count(&c, "old-r"), 0, "零后继关联");
            assert!(
                !has_write_revoke_conn(&c, "old-r").unwrap(),
                "撤销未写入（claim-only 行）——写出边界不误拦收尾"
            );
            assert_eq!(
                get_row(&c, "old-r").unwrap().unwrap().state,
                ActionState::Reserved,
                "旧动作定格不做（事务零写入）"
            );
        }
        // 对照：撤销先提交（正常 Resumed 路径）→ 后随 claim 必输
        store
            .register(
                &ActionContext {
                    action_id: "old-w".into(),
                    device_id: "dev-1".into(),
                    device_name: "iPhone".into(),
                    kind: ActionKind::Send,
                    key: key(),
                },
                ActionKind::Send,
                None,
                None,
                &hash,
                Some("原样正文"),
            )
            .unwrap();
        assert!(store.reserve("old-w", ControlRoute::DesktopIpc).unwrap());
        let r = store
            .manual_resume("old-w", "dev-1", "iPhone", "succ-w", "原样正文", Some("m"))
            .unwrap();
        assert!(matches!(r, ManualResume::Resumed { .. }));
        {
            let c = shared.lock().unwrap();
            assert!(has_write_revoke_conn(&c, "old-w").unwrap());
            assert!(
                !claim_write_right_conn(&c, "old-w", 3000).unwrap(),
                "撤销先到 → writer claim 必输（零首次写出）"
            );
            assert!(
                get_row(&c, "succ-w").unwrap().is_some(),
                "撤销胜出路径后继照建"
            );
        }
    }

    /// 【修复轮 Gate B #3】rebind_turn：**只补绑定槽位，不改写已受理事实**——
    /// state/receipt_json 原样；已绑定 / 非 accepted / 无屏障 / 已人工解除 → false。
    #[test]
    fn rebind_turn_only_fills_slot_without_rewriting_fact() {
        let c = mem();
        // accepted + 屏障在册 + 缺 turnId（补绑的主体形态）
        finish_with_barrier(&c, "rb-1", Delivery::Accepted, None, 1000);
        let before = get_row(&c, "rb-1").unwrap().unwrap();
        assert!(before.compat_outstanding && before.compat_turn_id.is_none());
        assert!(rebind_turn_conn(&c, "rb-1", "t-rb", 2000).unwrap());
        let after = get_row(&c, "rb-1").unwrap().unwrap();
        assert_eq!(after.state, before.state, "state 原样（已受理事实不改写）");
        assert_eq!(after.receipt, before.receipt, "receipt_json 原样");
        assert_eq!(
            after.compat_turn_id.as_deref(),
            Some("t-rb"),
            "只补绑定槽位"
        );
        assert!(after.compat_outstanding, "屏障保持（等待 Turn 终态证据）");
        assert!(
            !rebind_turn_conn(&c, "rb-1", "t-2", 2001).unwrap(),
            "已绑定 → false（幂等拒绝重复补绑）"
        );

        // 已人工解除 → false（单调守卫：解除后不回置绑定）
        finish_with_barrier(&c, "rb-2", Delivery::Accepted, None, 1000);
        assert!(matches!(
            force_release_barrier_conn(&c, "rb-2", "dev-1", 1500).unwrap(),
            ForceReleaseRow::Released(_)
        ));
        assert!(
            !rebind_turn_conn(&c, "rb-2", "t-x", 2002).unwrap(),
            "人工解除过的行不补绑"
        );

        // 非 accepted（unknown 保守屏障）→ false（补绑只服务已受理事实）
        finish_with_barrier(&c, "rb-3", Delivery::UnknownDelivery, None, 1000);
        assert!(!rebind_turn_conn(&c, "rb-3", "t-y", 2003).unwrap());
    }

    /// 复审 round 4（V2）：**收尾落 Unknown 演进 claim**（清 `claimed_at`）——
    /// 在途尝试结束后，人工继续的唯一后继出口不再被已收尾的旧尝试永久堵死
    ///（设计 §6.2 知情重复出口）。覆盖三条收尾臂 + 在途面保持 + 撤销单调性：
    /// * wrap-up 收尾（finish_with_turn_barrier unknown）：claim 清除 → 同一
    ///   manual-resume 重试建唯一后继，旧动作保持 Unknown、写出权已撤销；
    /// * 周期对账（mark_stale_reserved_unknown）与重启恢复（recover_one）同清；
    /// * 在途（未收尾）时 claim 仍在：manual-resume → `WriteRightObtained`。
    #[test]
    fn settle_unknown_evolves_write_claim_and_unlocks_manual_resume() {
        use crate::remote::pairing::DeviceStore;
        use crate::services::codex_control::{
            payload_hash, ActionContext, ActionKind, ActionPayload, ActionStore, ManualResume,
        };
        use crate::services::codex_desktop_ipc::types::{ControlRoute, ThreadKey};
        use std::sync::{Arc, Mutex};

        let claimed_at = |c: &Connection, id: &str| -> Option<i64> {
            c.query_row(
                "SELECT claimed_at FROM codex_write_revoke WHERE action_id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
            .flatten()
        };
        let key = || ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD.into(),
        };
        let hash = payload_hash(
            ActionKind::Send,
            &key(),
            None,
            None,
            &ActionPayload::Text("原样正文".into()),
        );

        // —— 臂 1：wrap-up 收尾（dispatch 任务 T 主体的唯一落账点）——
        let shared = Arc::new(Mutex::new(mem()));
        let store = ActionStore::new(DeviceStore::Owned(shared.clone()));
        store
            .register(
                &ActionContext {
                    action_id: "old-s".into(),
                    device_id: "dev-1".into(),
                    device_name: "iPhone".into(),
                    kind: ActionKind::Send,
                    key: key(),
                },
                ActionKind::Send,
                None,
                None,
                &hash,
                Some("原样正文"),
            )
            .unwrap();
        store.reserve("old-s", ControlRoute::DesktopIpc).unwrap();
        {
            let c = shared.lock().unwrap();
            assert!(
                claim_write_right_conn(&c, "old-s", 1000).unwrap(),
                "writer 取得写右"
            );
        }
        // 在途（未收尾）：人工继续被 claim 挡住（明确状态，非 converged——HTTP 映射
        // write_right_in_flight）
        assert!(matches!(
            store
                .manual_resume("old-s", "dev-1", "iPhone", "succ-s", "原样正文", Some("m"))
                .unwrap(),
            ManualResume::WriteRightObtained { .. }
        ));
        // 收尾：RPC 无回执 → wrap-up 预算耗尽 → unknown（wrapup 形态）
        {
            let c = shared.lock().unwrap();
            finish_with_turn_barrier_conn(
                &c,
                &ActionReceipt {
                    action_id: "old-s".into(),
                    delivery: Delivery::UnknownDelivery,
                    route: ControlRoute::DesktopIpc,
                    turn_id: None,
                    envelope_id: None,
                    reason_code: Some("wrapup_elapsed".into()),
                },
                None,
                2000,
            )
            .unwrap();
            assert!(
                claimed_at(&c, "old-s").is_none(),
                "V2：收尾落 Unknown ⇒ claim 演进（claimed_at 清除，行保留）"
            );
        }
        // 收尾后的知情新发：撤销 CAS 自然胜出 → 唯一后继；旧 Unknown 保持、写权撤销
        let r = store
            .manual_resume("old-s", "dev-1", "iPhone", "succ-s", "原样正文", Some("m"))
            .unwrap();
        assert!(
            matches!(r, ManualResume::Resumed { .. }),
            "收尾后人工继续走通：{r:?}"
        );
        {
            let c = shared.lock().unwrap();
            assert_eq!(
                get_row(&c, "old-s").unwrap().unwrap().state,
                ActionState::Unknown,
                "旧动作 Unknown 事实不改写"
            );
            assert!(
                has_write_revoke_conn(&c, "old-s").unwrap(),
                "人工继续撤销胜出：旧动作写出权撤销（写出边界永拦）"
            );
            assert_eq!(link_count(&c, "old-s"), 1, "唯一后继恰一个");
            assert!(get_row(&c, "succ-s").unwrap().is_some());
        }

        // —— 臂 2/3：周期对账与重启恢复的 reserved → unknown 同样演进 claim ——
        // old-m = 对账窗内（被 sweep）；old-c = 窗外（不被 sweep，单独验重启恢复臂）
        let c = mem();
        insert(&c, "old-m", Some("甲"), 1000);
        reserve_conn(&c, "old-m", ControlRoute::DesktopIpc, 1001).unwrap();
        claim_write_right_conn(&c, "old-m", 1002).unwrap();
        insert(&c, "old-c", Some("甲"), 65_000);
        reserve_conn(&c, "old-c", ControlRoute::DesktopIpc, 65_001).unwrap();
        claim_write_right_conn(&c, "old-c", 65_002).unwrap();
        let swept = mark_stale_reserved_unknown_conn(&c, 60_000, 70_000).unwrap();
        assert!(
            swept.action_rows().any(|(a, _)| a == "old-m"),
            "对账收尾命中（old-m）"
        );
        assert!(
            claimed_at(&c, "old-m").is_none(),
            "V2：对账 reserved→unknown 同事务清 claim"
        );
        assert!(
            claimed_at(&c, "old-c").is_some(),
            "窗外未收尾动作 claim 不动（sweep 不触）
        "
        );
        recover_one_conn(&c, "old-c", 80_000).unwrap();
        assert!(
            claimed_at(&c, "old-c").is_none(),
            "V2：重启恢复 reserved→unknown 同清 claim"
        );

        // —— 臂 4：崩溃残留兜底（决策点按活状态分支）——收尾与清 claim 两语句窗口
        // 内进程死亡的极端残留（unknown 行 + 陈旧 claim）：manual_resume 撤销无条件
        // 胜出并顺手清残留——知情新发出口永不因残留被堵死。
        let shared_z = Arc::new(Mutex::new(mem()));
        let store_z = ActionStore::new(DeviceStore::Owned(shared_z.clone()));
        store_z
            .register(
                &ActionContext {
                    action_id: "old-z".into(),
                    device_id: "dev-1".into(),
                    device_name: "iPhone".into(),
                    kind: ActionKind::Send,
                    key: key(),
                },
                ActionKind::Send,
                None,
                None,
                &hash,
                Some("原样正文"),
            )
            .unwrap();
        store_z.reserve("old-z", ControlRoute::DesktopIpc).unwrap();
        {
            let c = shared_z.lock().unwrap();
            claim_write_right_conn(&c, "old-z", 90_002).unwrap();
            // 绕过收尾演进（模拟崩溃残留）：直接定格 unknown、claim 留存
            c.execute(
                "UPDATE codex_actions SET state = 'unknown', updated_at = 90003 WHERE action_id = 'old-z'",
                [],
            )
            .unwrap();
        }
        let r = store_z
            .manual_resume("old-z", "dev-1", "iPhone", "succ-z", "原样正文", Some("m"))
            .unwrap();
        assert!(matches!(r, ManualResume::Resumed { .. }), "残留兜底：{r:?}");
        {
            let c = shared_z.lock().unwrap();
            assert!(claimed_at(&c, "old-z").is_none(), "残留 claim 顺手清除");
            assert!(
                has_write_revoke_conn(&c, "old-z").unwrap(),
                "撤销在册（写出边界永拦）"
            );
            assert_eq!(
                get_row(&c, "old-z").unwrap().unwrap().state,
                ActionState::Unknown
            );
        }
    }

    /// `codex_manual_resume` 行数（唯一后继 CAS 的断言面）。
    fn link_count(conn: &Connection, old_action_id: &str) -> usize {
        conn.query_row(
            "SELECT COUNT(*) FROM codex_manual_resume WHERE old_action_id = ?1",
            [old_action_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap() as usize
    }

    // ============================================================
    // UIA 共享屏障接线：真实临时 SQLite 文件测试
    // 内存库覆盖不了「关闭连接再打开」的重启面；本组夹具一律落真实文件。
    // ============================================================

    /// 建一个真实文件库并完成 schema/migration，返回持有的临时目录与文件路径。
    fn uia_file_db(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{name}.sqlite"));
        let conn = Connection::open(&path).unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        drop(conn);
        (dir, path)
    }

    /// 打开（或重开）同一路径；schema/migration 全部幂等，对应应用启动重连。
    fn uia_reopen(path: &std::path::Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        conn
    }

    /// UIA 登记（与 `ActionStore::register_reserved` 的 DAO 入口同形）：单事务
    /// reserved + 屏障 + phase='registered' + 审计。
    fn uia_register(c: &Connection, id: &str) -> Option<ActionRow> {
        insert_reserved_conn_signed(
            c,
            id,
            "dev-1",
            "iPhone",
            THREAD,
            "send",
            None,
            None,
            "hash-uia",
            Some("UIA 正文"),
            None,
            &format!("cm-{id}"),
            ControlRoute::DesktopUia,
            1000,
        )
        .unwrap()
    }

    fn uia_phase(c: &Connection, id: &str) -> Option<String> {
        c.query_row(
            "SELECT phase FROM codex_uia_action_phase WHERE action_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
    }

    fn uia_receipt(id: &str, delivery: Delivery) -> ActionReceipt {
        ActionReceipt {
            action_id: id.to_string(),
            delivery,
            route: ControlRoute::DesktopUia,
            turn_id: None,
            envelope_id: None,
            reason_code: Some("uia_terminal".into()),
        }
    }

    #[test]
    fn uia_expired_ticket_is_durable_and_cannot_admit_a_late_post() {
        let (_dir, path) = uia_file_db("uia-expired-ticket");
        let c = uia_reopen(&path);
        let ticket = UiaTicketIdentity {
            action_id: "signed-id",
            digest: "digest",
            device_id: "dev-1",
            thread_id: THREAD,
            host_id: "local",
        };
        mint_uia_ticket_conn(&c, &ticket, 1100).unwrap();
        drop(c);
        let c = uia_reopen(&path);
        assert!(!close_expired_uia_ticket_conn(&c, &ticket, 1099).unwrap());
        assert!(close_expired_uia_ticket_conn(&c, &ticket, 1100).unwrap());
        // 即使重启后系统时钟回拨，也不能复活已结案的 ID。
        assert!(matches!(
            uia_ticket_status_conn(&c, &ticket, 1099).unwrap(),
            UiaTicketStatus::Expired
        ));
        assert!(get_row(&c, ticket.action_id).unwrap().is_none());
    }

    /// IPC 已 reserved 且 writer 已取首次写权 → UIA 登记必须零副作用失败。
    #[test]
    fn uia_ipc_reserved_with_write_claim_blocks_uia_registration() {
        let (_dir, path) = uia_file_db("uia-ipc-reserved");
        let c = uia_reopen(&path);

        insert(&c, "ipc-1", Some("ipc"), 1000);
        assert!(reserve_conn(&c, "ipc-1", ControlRoute::DesktopIpc, 1100).unwrap());
        assert!(
            claim_write_right_conn(&c, "ipc-1", 1200).unwrap(),
            "IPC writer 已取首次写权"
        );

        let denied = insert_reserved_conn_signed(
            &c,
            "uia-1",
            "dev-1",
            "iPhone",
            THREAD,
            "send",
            None,
            None,
            "hash-uia",
            Some("UIA 正文"),
            None,
            "cm-uia",
            ControlRoute::DesktopUia,
            1300,
        )
        .unwrap();
        assert!(denied.is_none(), "IPC 在途占住同 thread → UIA 登记失败");
        assert!(
            get_row(&c, "uia-1").unwrap().is_none(),
            "失败登记不留半截行"
        );
        assert_eq!(uia_phase(&c, "uia-1"), None, "失败登记不建 UIA 阶段行");
        assert!(
            !has_write_revoke_conn(&c, "uia-1").unwrap(),
            "失败登记不得为 UIA 动作取得写权"
        );

        // IPC 的在途事实不受这次失败登记干扰。
        assert!(
            claim_write_right_conn(&c, "ipc-1", 1400).unwrap(),
            "IPC 写权幂等重取不受干扰"
        );
        let ipc = get_row(&c, "ipc-1").unwrap().unwrap();
        assert_eq!(ipc.route, ControlRoute::DesktopIpc);
        assert_eq!(ipc.state, ActionState::Reserved);
    }

    /// UIA 先登记 → 同 thread 的 IPC claim 首次写权必须失败（屏障跨通道共享）。
    #[test]
    fn uia_registered_barrier_blocks_ipc_claim_write_right() {
        let (_dir, path) = uia_file_db("uia-barrier-claim");
        let c = uia_reopen(&path);

        let uia = uia_register(&c, "uia-1").unwrap();
        assert_eq!(uia.state, ActionState::Reserved);
        assert_eq!(uia.route, ControlRoute::DesktopUia);
        assert!(uia.compat_outstanding, "UIA 登记即建立共享屏障");
        assert_eq!(uia_phase(&c, "uia-1").as_deref(), Some("registered"));

        insert(&c, "ipc-1", Some("ipc"), 1100);
        assert!(reserve_conn(&c, "ipc-1", ControlRoute::DesktopIpc, 1200).unwrap());
        assert!(
            !claim_write_right_conn(&c, "ipc-1", 1300).unwrap(),
            "UIA 共享屏障在册 → IPC 首次写权 CAS 必输"
        );
        let claimed: Option<i64> = c
            .query_row(
                "SELECT claimed_at FROM codex_write_revoke WHERE action_id='ipc-1'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(claimed, None, "写权失败不落 claim 行");

        // 屏障按 thread 隔离：另一 thread 的 IPC claim 不受影响。
        insert_on(&c, "other-thread", "ipc-other", Some("x"), 1400);
        assert!(reserve_conn(&c, "ipc-other", ControlRoute::DesktopIpc, 1500).unwrap());
        assert!(claim_write_right_conn(&c, "ipc-other", 1600).unwrap());
    }

    /// 关闭重开（真实文件）→ reserved 恢复 unknown 且 UIA 屏障保留，IPC 仍被拦。
    #[test]
    fn uia_reopen_recovers_unknown_and_keeps_shared_barrier() {
        let (_dir, path) = uia_file_db("uia-reopen");
        {
            let c = uia_reopen(&path);
            let uia = uia_register(&c, "uia-reopen-1").unwrap();
            assert!(uia.compat_outstanding);
            c.execute(
                "UPDATE codex_uia_action_phase SET phase = 'about_to_submit' WHERE action_id = ?1",
                ["uia-reopen-1"],
            )
            .unwrap();
            assert_eq!(
                uia_phase(&c, "uia-reopen-1").as_deref(),
                Some("about_to_submit")
            );
        } // 关闭连接 = 应用退出

        {
            let c = uia_reopen(&path);
            assert_eq!(
                recover_reserved_conn(&c, 2000).unwrap(),
                1,
                "重开后 reserved → unknown"
            );
            let row = get_row(&c, "uia-reopen-1").unwrap().unwrap();
            assert_eq!(row.state, ActionState::Unknown);
            assert_eq!(row.route, ControlRoute::DesktopUia);
            assert!(row.compat_outstanding, "UIA 屏障跨关闭重开保留");
            assert_eq!(
                uia_phase(&c, "uia-reopen-1").as_deref(),
                Some("about_to_submit"),
                "UIA 阶段记录持久化"
            );
            assert!(
                has_compat_fence_conn(&c, THREAD).unwrap(),
                "UIA unknown + 屏障进入 thread 待处理视图"
            );
            assert_eq!(
                row.receipt.unwrap().reason_code.as_deref(),
                Some("process_restart")
            );

            insert(&c, "ipc-after", Some("ipc"), 2100);
            assert!(reserve_conn(&c, "ipc-after", ControlRoute::DesktopIpc, 2200).unwrap());
            assert!(
                !claim_write_right_conn(&c, "ipc-after", 2300).unwrap(),
                "重开后屏障仍在 → IPC 写权仍被拦"
            );
        }

        {
            // 二次重开：UIA 行已是 unknown，恢复幂等（ipc-after 仍是 reserved，
            // 会自行恢复——这里只核对 UIA 行的屏障事实不被再次改写）。
            let c = uia_reopen(&path);
            recover_reserved_conn(&c, 3000).unwrap();
            let row = get_row(&c, "uia-reopen-1").unwrap().unwrap();
            assert_eq!(row.state, ActionState::Unknown);
            assert_eq!(row.route, ControlRoute::DesktopUia);
            assert!(row.compat_outstanding);
            assert_eq!(
                uia_phase(&c, "uia-reopen-1").as_deref(),
                Some("about_to_submit")
            );
        }
    }

    /// 终态确认：submit_attempted 之前一律拒绝；成功后落 accepted 并清共享屏障。
    #[test]
    fn uia_pre_submit_recovery_clears_fence_and_preserves_side_effect_class() {
        for (phase, reason) in [
            ("registered", "uia_restart_not_touched"),
            ("navigated", "uia_restart_navigation_only"),
            ("about_to_fill", "uia_restart_editor_may_be_touched"),
            ("filled", "uia_restart_editor_may_be_touched"),
        ] {
            let (_dir, path) = uia_file_db(phase);
            {
                let c = uia_reopen(&path);
                uia_register(&c, "uia-before-submit").unwrap();
                c.execute("UPDATE codex_uia_action_phase SET phase = ?1", [phase])
                    .unwrap();
            }
            let c = uia_reopen(&path);
            assert_eq!(recover_reserved_conn(&c, 2000).unwrap(), 1);
            assert_eq!(recover_reserved_conn(&c, 2001).unwrap(), 0);
            let row = get_row(&c, "uia-before-submit").unwrap().unwrap();
            assert_eq!(row.state, ActionState::Rejected);
            assert!(!row.compat_outstanding);
            let receipt = row.receipt.unwrap();
            assert_eq!(receipt.delivery, Delivery::NotSent);
            assert_eq!(receipt.reason_code.as_deref(), Some(reason));
            insert(&c, "ipc-after", Some("ipc"), 2100);
            assert!(reserve_conn(&c, "ipc-after", ControlRoute::DesktopIpc, 2200).unwrap());
            assert!(claim_write_right_conn(&c, "ipc-after", 2300).unwrap());
        }
    }

    #[test]
    fn uia_finish_rejects_before_submit_attempted_and_clears_barrier_after() {
        let (_dir, path) = uia_file_db("uia-finish");
        let c = uia_reopen(&path);

        let uia = uia_register(&c, "uia-finish-1").unwrap();
        assert!(uia.compat_outstanding);
        let receipt = uia_receipt("uia-finish-1", Delivery::Accepted);

        for phase in ["registered", "filled", "about_to_submit"] {
            c.execute(
                "UPDATE codex_uia_action_phase SET phase=?2 WHERE action_id=?1",
                params!["uia-finish-1", phase],
            )
            .unwrap();
            assert!(
                finish_conn(&c, &receipt, 2000).is_err(),
                "phase={phase} 未到 submit_attempted → 终态确认必须拒绝"
            );
            let row = get_row(&c, "uia-finish-1").unwrap().unwrap();
            assert_eq!(row.state, ActionState::Reserved, "phase={phase}");
            assert!(row.compat_outstanding, "phase={phase}");
        }

        // UIA 动作不得用 IPC 冒充回执落账（即使已 submit_attempted）。
        c.execute(
            "UPDATE codex_uia_action_phase SET phase='submit_attempted' WHERE action_id=?1",
            ["uia-finish-1"],
        )
        .unwrap();
        let wrong_route = ActionReceipt {
            route: ControlRoute::DesktopIpc,
            ..receipt.clone()
        };
        assert!(
            finish_conn(&c, &wrong_route, 2050).is_err(),
            "UIA 动作不接受 IPC 回执"
        );
        assert_eq!(
            get_row(&c, "uia-finish-1").unwrap().unwrap().state,
            ActionState::Reserved
        );

        finish_conn(&c, &receipt, 2100).unwrap();
        let row = get_row(&c, "uia-finish-1").unwrap().unwrap();
        assert_eq!(row.state, ActionState::Accepted);
        assert!(!row.compat_outstanding, "UIA 成功确认同事务清共享屏障");
        assert!(!has_compat_fence_conn(&c, THREAD).unwrap());
        assert_eq!(row.receipt.unwrap().delivery, Delivery::Accepted);
        assert!(
            finish_conn(&c, &receipt, 2200).is_err(),
            "终态重放 = Conflict，不再改写屏障"
        );
    }

    /// T4 4.3：末端写许可在单条读快照内同时核对原动作属主/屏障、设备有效与暂停。
    #[cfg(windows)]
    #[test]
    fn uia_final_write_permit_checks_device_action_barrier_and_pause() {
        const DEVICE: &str = "permit-device";
        const ACTION: &str = "permit-action";
        let c = mem();
        let now = 1_700_000_000_000i64;
        crate::remote::pairing::persist_device(
            &c,
            &crate::remote::pairing::NewDevice {
                id: DEVICE.into(),
                name: "iPhone".into(),
                ua: "permit".into(),
                origin_ip: "127.0.0.1".into(),
                via: String::new(),
                paired_at: now,
            },
        )
        .unwrap();
        let identity = UiaTicketIdentity {
            action_id: ACTION,
            digest: "permit-digest",
            device_id: DEVICE,
            thread_id: THREAD,
            host_id: "local",
        };
        mint_uia_ticket_conn(&c, &identity, now + 60_000).unwrap();
        assert_eq!(
            register_ticketed_uia_conn(&c, &identity, "iPhone", "permit-hash", None, false, now)
                .unwrap(),
            UiaTicketRegistration::Reserved
        );
        let permit = |action: &str, device: &str, thread: &str| {
            uia_final_write_permit_conn(&c, action, device, thread, now).unwrap()
        };
        assert_eq!(permit(ACTION, DEVICE, THREAD), Ok(()));
        assert_eq!(
            permit(ACTION, "other-device", THREAD),
            Err("uia_action_not_owned")
        );
        assert_eq!(
            permit(ACTION, DEVICE, "other-thread"),
            Err("uia_action_not_owned")
        );
        assert_eq!(
            permit("missing-action", DEVICE, THREAD),
            Err("uia_action_not_owned")
        );

        c.execute(
            "UPDATE codex_actions SET barrier_force_released_at=?2 WHERE action_id=?1",
            params![ACTION, now],
        )
        .unwrap();
        assert_eq!(permit(ACTION, DEVICE, THREAD), Err("uia_barrier_lost"));
        c.execute(
            "UPDATE codex_actions SET barrier_force_released_at=NULL WHERE action_id=?1",
            [ACTION],
        )
        .unwrap();

        c.execute(
            "INSERT INTO codex_queue_pause(thread_id,paused_at,pause_reason) VALUES (?1,?2,'test')",
            params![THREAD, now],
        )
        .unwrap();
        assert_eq!(permit(ACTION, DEVICE, THREAD), Err("uia_queue_paused"));
        c.execute("DELETE FROM codex_queue_pause WHERE thread_id=?1", [THREAD])
            .unwrap();

        assert_eq!(
            crate::remote::pairing::revoke_device(&c, DEVICE).unwrap(),
            1
        );
        assert_eq!(permit(ACTION, DEVICE, THREAD), Err("device_revoked"));
    }

    /// Critical 2：登记事务内原子判定 W4 用途。普通票据登记撞上用途行必须返回
    /// `W4Purpose`（专用拒绝）且零账本写入；只有 W4 验拒发分支显式放行才可
    /// 登记 `Reserved`，绝不允许把 W4 动作注册成普通动作。
    #[cfg(windows)]
    #[test]
    fn uia_w4_purpose_blocks_normal_ticket_registration() {
        const DEVICE: &str = "w4-purpose-device";
        const ACTION: &str = "w4-purpose-action";
        let c = mem();
        let now = 1_700_000_000_000i64;
        crate::remote::pairing::persist_device(
            &c,
            &crate::remote::pairing::NewDevice {
                id: DEVICE.into(),
                name: "iPhone".into(),
                ua: "w4-purpose".into(),
                origin_ip: "127.0.0.1".into(),
                via: String::new(),
                paired_at: now,
            },
        )
        .unwrap();
        let identity = UiaTicketIdentity {
            action_id: ACTION,
            digest: "w4-purpose-digest",
            device_id: DEVICE,
            thread_id: THREAD,
            host_id: "local",
        };
        mint_uia_ticket_conn(&c, &identity, now + 60_000).unwrap();
        c.execute(
            "INSERT INTO codex_uia_w4_purpose \
               (action_id,device_id,thread_id,host_id,payload_digest,expires_at,purpose,created_at) \
             VALUES (?1,?2,?3,'local','w4-purpose-hash',?4,'w4_verify_refusal',?5)",
            params![ACTION, DEVICE, THREAD, now + 60_000, now],
        )
        .unwrap();

        assert_eq!(
            register_ticketed_uia_conn(
                &c,
                &identity,
                "iPhone",
                "w4-purpose-hash",
                None,
                false,
                now,
            )
            .unwrap(),
            UiaTicketRegistration::W4Purpose,
            "普通登记不得把 W4 用途动作写成 Reserved"
        );
        assert!(
            get_row(&c, ACTION).unwrap().is_none(),
            "拒绝登记必须零账本写入"
        );
        let disposition: Option<String> = c
            .query_row(
                "SELECT disposition FROM codex_uia_action_ticket WHERE action_id=?1",
                [ACTION],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(disposition, None, "拒绝登记不得标记原票 registered");

        assert_eq!(
            register_ticketed_uia_conn(
                &c,
                &identity,
                "iPhone",
                "w4-purpose-hash",
                None,
                true,
                now,
            )
            .unwrap(),
            UiaTicketRegistration::Reserved,
            "只有 W4 验拒发分支允许登记 Reserved"
        );
        let row = get_row(&c, ACTION).unwrap().unwrap();
        assert_eq!(row.route, ControlRoute::DesktopUia);
        assert_eq!(row.state, ActionState::Reserved);
    }

    /// 普通无票登记路径（`ActionStore::register_reserved` / UIA Journal 兜底）
    /// 同样必须在事务内看用途行：存在即拒绝，且不影响无用途动作。
    #[cfg(windows)]
    #[test]
    fn uia_w4_purpose_blocks_ordinary_reserved_registration() {
        const DEVICE: &str = "w4-ordinary-device";
        const ACTION: &str = "w4-ordinary-action";
        let c = mem();
        let now = 1_700_000_000_000i64;
        c.execute(
            "INSERT INTO codex_uia_w4_purpose \
               (action_id,device_id,thread_id,host_id,payload_digest,expires_at,purpose,created_at) \
             VALUES (?1,?2,?3,'local','w4-ordinary-hash',?4,'w4_verify_refusal',?5)",
            params![ACTION, DEVICE, THREAD, now + 60_000, now],
        )
        .unwrap();
        let register = |action: &str| {
            insert_reserved_conn_signed(
                &c,
                action,
                DEVICE,
                "iPhone",
                THREAD,
                "send",
                None,
                None,
                "w4-ordinary-hash",
                Some("UIA 正文"),
                None,
                &format!("cm-{action}"),
                ControlRoute::DesktopUia,
                now,
            )
            .unwrap()
        };
        assert!(register(ACTION).is_none(), "有用途行的动作不得走普通登记");
        assert!(
            get_row(&c, ACTION).unwrap().is_none(),
            "拒绝登记必须零账本写入"
        );
        assert!(
            register("w4-ordinary-unaffected").is_some(),
            "无用途行的普通 UIA 登记行为必须不变"
        );
    }

    /// T6 P1-1：`bind` 的 IMMEDIATE CAS —— 同完整元组幂等回同一 revision、
    /// 不同元组/普通登记抢先/旧行占用/过期票全部零写冲突或拒绝。
    #[cfg(windows)]
    #[test]
    fn uia_w4_purpose_bind_cas_is_idempotent_and_conflict_safe() {
        const DEVICE: &str = "w4-bind-device";
        const ACTION: &str = "w4-bind-action";
        let c = mem();
        let now = 1_700_000_000_000i64;
        crate::remote::pairing::persist_device(
            &c,
            &crate::remote::pairing::NewDevice {
                id: DEVICE.into(),
                name: "iPhone".into(),
                ua: "w4-bind".into(),
                origin_ip: "127.0.0.1".into(),
                via: String::new(),
                paired_at: now,
            },
        )
        .unwrap();
        let identity = UiaTicketIdentity {
            action_id: ACTION,
            digest: "w4-bind-ticket-digest",
            device_id: DEVICE,
            thread_id: THREAD,
            host_id: "local",
        };
        mint_uia_ticket_conn(&c, &identity, now + 60_000).unwrap();
        let bind = |generation: &str, revision: i64, payload: &str, expires: i64| {
            bind_uia_w4_purpose_conn(
                &c,
                ACTION,
                DEVICE,
                THREAD,
                "local",
                identity.digest,
                generation,
                revision,
                payload,
                expires,
                now,
            )
            .unwrap()
        };
        assert_eq!(
            bind("gen-1", 0, "w4-bind-payload", now + 50_000),
            UiaW4BindOutcome::Bound(1)
        );
        // 同完整元组：幂等回同一 revision，不续期、不覆写。
        assert_eq!(
            bind("gen-1", 0, "w4-bind-payload", now + 50_000),
            UiaW4BindOutcome::Idempotent(1)
        );
        let (generation, revision, purpose_revision, stored_expires): (String, i64, i64, i64) = c
            .query_row(
                "SELECT draft_generation,draft_revision,purpose_revision,expires_at \
                 FROM codex_uia_w4_purpose WHERE action_id=?1",
                [ACTION],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(generation, "gen-1");
        assert_eq!(revision, 0);
        assert_eq!(purpose_revision, 1);
        assert_eq!(stored_expires, now + 50_000);
        // 不同元组：冲突且零覆写。
        assert_eq!(
            bind("gen-2", 0, "w4-bind-payload", now + 50_000),
            UiaW4BindOutcome::Conflict
        );
        assert_eq!(
            bind("gen-1", 1, "w4-bind-payload", now + 50_000),
            UiaW4BindOutcome::Conflict
        );
        assert_eq!(
            bind("gen-1", 0, "other-payload", now + 50_000),
            UiaW4BindOutcome::Conflict
        );
        assert!(get_row(&c, ACTION).unwrap().is_none());

        // 普通登记抢先：动作行已存在 → bind 冲突、零用途行、零动作改写。
        let raced_identity = UiaTicketIdentity {
            action_id: "w4-bind-raced",
            digest: "w4-bind-raced-digest",
            device_id: DEVICE,
            thread_id: THREAD,
            host_id: "local",
        };
        mint_uia_ticket_conn(&c, &raced_identity, now + 60_000).unwrap();
        insert_reserved_conn_signed(
            &c,
            raced_identity.action_id,
            DEVICE,
            "iPhone",
            THREAD,
            "send",
            None,
            None,
            "w4-bind-raced-payload",
            Some("raced"),
            None,
            "cm-raced",
            ControlRoute::DesktopUia,
            now,
        )
        .unwrap()
        .expect("普通登记应先成功");
        assert_eq!(
            bind_uia_w4_purpose_conn(
                &c,
                raced_identity.action_id,
                DEVICE,
                THREAD,
                "local",
                raced_identity.digest,
                "gen-1",
                0,
                "w4-bind-raced-payload",
                now + 50_000,
                now,
            )
            .unwrap(),
            UiaW4BindOutcome::Conflict
        );
        assert!(uia_w4_purpose_conn(&c, raced_identity.action_id)
            .unwrap()
            .is_none());
        assert!(get_row(&c, raced_identity.action_id).unwrap().is_some());

        // 过期票：拒绝且零用途行。
        let expired_identity = UiaTicketIdentity {
            action_id: "w4-bind-expired",
            digest: "w4-bind-expired-digest",
            device_id: DEVICE,
            thread_id: THREAD,
            host_id: "local",
        };
        mint_uia_ticket_conn(&c, &expired_identity, now - 1).unwrap();
        assert_eq!(
            bind_uia_w4_purpose_conn(
                &c,
                expired_identity.action_id,
                DEVICE,
                THREAD,
                "local",
                expired_identity.digest,
                "gen-1",
                0,
                "w4-bind-expired-payload",
                now + 50_000,
                now,
            )
            .unwrap(),
            UiaW4BindOutcome::TicketInvalid
        );
        assert!(uia_w4_purpose_conn(&c, expired_identity.action_id)
            .unwrap()
            .is_none());

        // 旧行（新列 NULL）保持占用：不得再认领。
        let legacy_identity = UiaTicketIdentity {
            action_id: "w4-bind-legacy",
            digest: "w4-bind-legacy-digest",
            device_id: DEVICE,
            thread_id: THREAD,
            host_id: "local",
        };
        mint_uia_ticket_conn(&c, &legacy_identity, now + 60_000).unwrap();
        c.execute(
            "INSERT INTO codex_uia_w4_purpose \
               (action_id,device_id,thread_id,host_id,payload_digest,ticket_digest,expires_at,purpose,created_at) \
             VALUES (?1,?2,?3,'local','w4-bind-legacy-payload',?4,?5,'w4_verify_refusal',?6)",
            params![
                legacy_identity.action_id,
                DEVICE,
                THREAD,
                legacy_identity.digest,
                now + 50_000,
                now
            ],
        )
        .unwrap();
        let legacy = uia_w4_purpose_conn(&c, legacy_identity.action_id)
            .unwrap()
            .unwrap();
        assert!(!uia_w4_purpose_has_binding(&legacy));
        assert_eq!(
            bind_uia_w4_purpose_conn(
                &c,
                legacy_identity.action_id,
                DEVICE,
                THREAD,
                "local",
                legacy_identity.digest,
                "gen-1",
                0,
                "w4-bind-legacy-payload",
                now + 50_000,
                now,
            )
            .unwrap(),
            UiaW4BindOutcome::Conflict
        );
    }

    #[test]
    fn release_aborted_nq_barriers_only_clears_turn_aborted_and_preserves_unknowns() {
        let c = mem();
        let device = "dev-aborted-test";
        let now = 1_700_000_000_000i64;
        for (aid, reason) in [
            ("nq-aborted-1", "nq_turn_aborted"),
            ("nq-malformed-1", "nq_rollout_malformed"),
            ("nq-gen-1", "nq_host_generation_changed"),
        ] {
            c.execute(
                "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, payload_hash, client_message_id, state, route, compat_outstanding, created_at, updated_at)
                 VALUES (?1, ?2, 'dev', ?3, 'send', 'h', ?1, 'unknown', 'desktop_native_queue', 1, ?4, ?4)",
                params![aid, device, THREAD, now],
            )
            .unwrap();
            c.execute(
                "INSERT INTO codex_native_queue_actions (action_id, ticket_digest, host_generation, package_version, cli_version, cli_path_digest, rollout_path_digest, watermark_json, phase, might_have_submitted, reason_code, created_at, updated_at)
                 VALUES (?1, 'td', 'hg', 'pv', 'cv', 'cpd', 'rpd', '{}', 'unknown', 1, ?2, ?3, ?3)",
                params![aid, reason, now],
            )
            .unwrap();
        }

        let released = release_aborted_nq_barriers_conn(&c, THREAD, now + 1000).unwrap();
        assert_eq!(released, 1);

        let outstanding = |aid: &str| -> i64 {
            c.query_row(
                "SELECT compat_outstanding FROM codex_actions WHERE action_id = ?1",
                [aid],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(outstanding("nq-aborted-1"), 0);
        assert_eq!(outstanding("nq-malformed-1"), 1);
        assert_eq!(outstanding("nq-gen-1"), 1);

        // 验证 clear_interrupt_pending_pause_conn 只清 interrupt_pending、保留 user_pause
        c.execute(
            "INSERT INTO codex_queue_pause (thread_id, paused_at, pause_reason, pause_token)
             VALUES (?1, ?2, 'interrupt_pending', 'tok-auto')",
            params![THREAD, now],
        )
        .unwrap();
        assert_eq!(clear_interrupt_pending_pause_conn(&c, THREAD).unwrap(), 1);
        assert!(queue_pause_conn(&c, THREAD).unwrap().is_none());

        c.execute(
            "INSERT INTO codex_queue_pause (thread_id, paused_at, pause_reason, pause_token)
             VALUES (?1, ?2, 'user_pause', 'tok-user')",
            params![THREAD, now],
        )
        .unwrap();
        assert_eq!(clear_interrupt_pending_pause_conn(&c, THREAD).unwrap(), 0);
        assert!(queue_pause_conn(&c, THREAD).unwrap().is_some());
    }
}
