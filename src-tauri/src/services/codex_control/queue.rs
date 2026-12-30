//! 持久动作串行调度（Task 7）：`ActionStore` 包装 `DeviceStore`，在 `codex_actions`
//! 表上实现动作登记/派发/落账、普通消息持久 FIFO 与重启恢复，以及 PR #117 兼容
//! fence 的读写与只读核对（reconcile）。
//!
//! 锁纪律：`DeviceStore::with()` 不可重入——本类型每个公开方法恰好一次 `with()`
//! （SQL 全在闭包内完成），**绝不跨 await 持 DB 锁**（调度等待在 `CodexControlRouter`
//! 的 tokio 锁上）。DB 失败一律 `StoreError::Database` 向上传播，调用方（router）
//! 据此零投递。
#[cfg(all(windows, feature = "codex-ordinary-native"))]
mod windows_stop_attempts;

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::database::dao::codex_actions as dao;
use crate::database::dao::codex_actions::StopPauseRow;
use crate::inject::headless::codex::{production_queue_holds, QueueEvidence};
use crate::inject::normalize::compose_injection_flagged;
use crate::remote::pairing::{self, DeviceStore};
use crate::services::codex_desktop_ipc::async_question::AsyncAnswerRoute;
use crate::services::codex_desktop_ipc::capability::ObservedTarget;
use crate::services::codex_desktop_ipc::types::{
    new_uuid, ActionKind, ActionReceipt, ActionState, CodexActionView, ControlRoute, ProtocolError,
    ThreadKey, ThreadProjection,
};
use crate::services::codex_question_skip::live::{
    Claim, ClaimKind, ClaimsLayer, ClaimsScope, ClaimsUpdate, FactUpdate, LiveFact, LiveFactKey,
    LiveRefusal, QuestionSkipLive,
};

use super::ActionContext;

// ============================================================
// 错误与载荷哈希
// ============================================================

/// 动作账本错误。`Conflict` = 同 action_id 重放但载荷/设备/会话不一致、CAS 失败、
/// 非法状态跃迁（如 reserved 未终态就清 fence）；`Database` = DB 失败（零投递语义）。
/// 开发者面错误（HTTP 层映射在 Task 8），无用户可见文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    Conflict,
    Database(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => write!(f, "codex action conflict"),
            Self::Database(e) => write!(f, "codex action store db error: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// 参与 payload hash 的载荷（审批答案只存 hash 不存原文——账本同规）。
/// `Answers` 用 `BTreeMap` 保证序列化按键排序（有序答案规范序列化）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionPayload {
    Text(String),
    Answers(BTreeMap<String, Vec<String>>),
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn kind_str(kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::Send => "send",
        ActionKind::CommandApproval => "command_approval",
        ActionKind::FileChangeApproval => "file_change_approval",
        ActionKind::PermissionsApproval => "permissions_approval",
        ActionKind::UserInput => "user_input",
        // 打断不进动作账本（仅供 ActionContext/审计语义如实），映射仅为 match 穷尽。
        ActionKind::AsyncQuestion => "async_question",
        // 打断不进动作账本（仅供 ActionContext/审计语义如实），映射仅为 match 穷尽。
        ActionKind::Interrupt => "interrupt",
    }
}

/// T07：**会开启真实回合**的动作（Accepted/Unknown 时需持久回合屏障与对账）。
///
/// 普通消息与异步正式答题都开启回合；审批/问答（原生响应）不开启新回合。
pub fn action_opens_turn(kind: ActionKind) -> bool {
    matches!(kind, ActionKind::Send | ActionKind::AsyncQuestion)
}

/// T07：**普通消息 FIFO** 只接收 `send`（异步答题有独立入口，绝不借 FIFO 偷发
/// 信封；暂停/百科顺序语义不同）。
pub fn action_is_fifo_message(kind: ActionKind) -> bool {
    matches!(kind, ActionKind::Send)
}

fn kind_from_str(s: &str) -> Option<ActionKind> {
    match s {
        "send" => Some(ActionKind::Send),
        "command_approval" => Some(ActionKind::CommandApproval),
        "file_change_approval" => Some(ActionKind::FileChangeApproval),
        "permissions_approval" => Some(ActionKind::PermissionsApproval),
        "user_input" => Some(ActionKind::UserInput),
        "async_question" => Some(ActionKind::AsyncQuestion),
        "interrupt" => Some(ActionKind::Interrupt),
        _ => None,
    }
}

/// 动作载荷指纹（计划 Task 7 明文：现有 sha2 对 kind/thread/requestKey/contextToken/
/// 原文或有序答案做**规范化序列化**——不能只 hash 文本，否则换 thread 重放同文本
/// 会被误判幂等）。canonical JSON（键排序、无空白）后 sha256 hex。
pub fn payload_hash(
    kind: ActionKind,
    key: &ThreadKey,
    request_key: Option<&str>,
    context_token: Option<&str>,
    payload: &ActionPayload,
) -> String {
    let payload_json = match payload {
        ActionPayload::Text(t) => serde_json::json!({ "type": "text", "text": t }),
        ActionPayload::Answers(a) => serde_json::json!({ "type": "answers", "answers": a }),
    };
    let doc = serde_json::json!({
        "kind": kind_str(kind),
        "thread": { "hostId": key.host_id, "threadId": key.thread_id },
        "requestKey": request_key,
        "contextToken": context_token,
        "payload": payload_json,
    });
    sha256_hex(doc.to_string().as_bytes())
}

/// 已组装文本（wire 文本）的 hash——兼容兜底 bridge 在记录 rollout 基线时一并登记，
/// 供 reconcile 在 rollout 追加段中唯一匹配该次用户输入。与 [`payload_hash`]（账本
/// 指纹，含 kind/thread）用途不同：本函数就是纯文本 sha256。
pub fn wire_text_hash(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

/// 毫秒级 UNIX 时间（本 crate 单点；remote 层装配的 claim 闭包同样消费）。
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ============================================================
// ActionStore
// ============================================================

/// 重启后调度所需的完整发送输入（内部读取类型，不发给浏览器）：
/// FIFO 顺序（seq）+ 原文（来源标记恢复后仍只组装一次）+ 原 client_message_id
///（重试同 action 不生成新 id）。
#[derive(Debug, Clone)]
pub struct QueuedAction {
    pub seq: i64,
    pub ctx: ActionContext,
    /// 登记时冻结的最终 wire 文本（`signature_applied=Some(_)` 的行）；
    /// 旧行（None）为原文，派发时按升级前语义（恒带签名）组装一次。
    pub raw_text: String,
    /// 签名冻结值：Some(true)=已签名，Some(false)=裸正文，None=旧行。
    pub signature_applied: Option<bool>,
    pub client_message_id: String,
    /// D24（2026-11-26 复审裁决）：该 queued 行自身仍带未解屏障
    /// （`compat_outstanding=1`；正常队列行恒为 false，属人工/异常中间态）。
    /// 自动接力遇到它为 true 时**停在队首**，不再像旧 P11 那样跳过它派后继。
    pub has_compat_barrier: bool,
}

/// 动作账本（包装 `DeviceStore`；生产 = 全局库，测试 = 内存库注入）。
/// H04：重放判定用的账本快照（只读）。
pub struct ActionSnapshot {
    pub request_key: Option<String>,
    pub context_token: Option<String>,
    pub kind: String,
    pub payload_hash: String,
    pub receipt: Option<ActionReceipt>,
    pub state: crate::services::codex_desktop_ipc::types::ActionState,
    /// 账本路由。保留行即使尚无回执（reserved）也必须能核对归属，
    /// 不能只靠 `receipt.route`（reserved 行 receipt 为空）。
    pub route: crate::services::codex_desktop_ipc::types::ControlRoute,
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) enum UiaPhaseAdvance {
    Advanced,
    Stale,
    Refused(&'static str),
}

pub struct ActionStore {
    store: DeviceStore,
    /// Source/live 门禁共享事实（hub 装配点注入与 adapter 同一份 Arc；未装配 =
    /// 权威事实 Unknown → 接点不提交任何事实）。
    question_skip_live: std::sync::OnceLock<std::sync::Arc<QuestionSkipLive>>,
    /// B-R2 复审：Stop 事实写点/装载的临界区串行——消除「新读越过在途旧写 →
    /// 旧票 finish 被 epoch CAS 拒 → live 永久保留过期值」的交错窗口（Stop 的
    /// 通用 epoch 协议不登记在途写，读可越过挂起的写）。stop 事件低频，全局
    /// 单锁足够；锁序恒为 gate → store(with) → live 内部锁，无反向获取。
    stop_facts_gate_lock: std::sync::Mutex<()>,
    auto_relay_changes: tokio::sync::watch::Sender<u64>,
}

struct AutoRelayChangeOnDrop<'a>(&'a tokio::sync::watch::Sender<u64>);
impl Drop for AutoRelayChangeOnDrop<'_> {
    fn drop(&mut self) {
        self.0
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }
}

/// 人工解除保守屏障的结果（2026-10-19 无出口屏障修复；HTTP 映射在 remote::codex_ipc：
/// NotFound→404，Released/AlreadyReleased→200，NotEligible→409）。
#[derive(Debug)]
pub enum BarrierRelease {
    /// 不存在 / 非属主设备（不给存在性预言机）
    NotFound,
    /// 本次解除成功（解除后的动作视图 + thread 标识——调用方据此清内存 Turn
    /// 顺序限制并接力 flush）
    Released {
        view: CodexActionView,
        thread_id: String,
    },
    /// 幂等命中：此前已人工解除（返回当前视图；零新写入零审计）
    AlreadyReleased {
        view: CodexActionView,
        thread_id: String,
    },
    /// 不在人工解除范围 → 409。`barrier_in_register` = 派发在飞且将有/已有自动落账
    /// 路径（保守屏障在册，或 compat 兜底回合在飞——handoff 与 fence 武装之间 fence
    /// 尚未落库的瞬态窗口也算，PR #165 终审 Minor：该窗口回 `no_barrier` 会误导排障）；
    /// false = 屏障已被自动路径解除/从未在册。
    NotEligible {
        view: CodexActionView,
        barrier_in_register: bool,
    },
}

/// S4：人工继续（撤销旧派发权 + 解除屏障 + 建唯一后继，同一持久事务内一致完成）
/// 的结果（HTTP 映射在 remote::codex_ipc）。
#[derive(Debug)]
pub enum ManualResume {
    /// 确认期间原动作已收敛（accepted/rejected/cancelled）→ 返回最新状态；
    /// **不建后继、不重发**（设计 §6.2「按过期确认自动再发」的禁止项）。
    Converged { view: CodexActionView },
    /// 幂等重放 / 并发输家：后继已存在。返回原动作视图 + 既有后继 actionId
    ///（输家收到已收敛的最新状态，其自带的新 actionId 不登记）。
    AlreadyResumed {
        view: CodexActionView,
        successor_action_id: String,
    },
    /// 复审 R-T1：写右已被 writer 取得（claim 胜出于撤销）——旧动作**可能已
    /// 投递**且派发尝试仍在途（未收尾）。不建后继、不重发；HTTP 映射为独立状态
    /// `write_right_in_flight`（复审 round 4 V2：**不得**返回 converged——「已收敛」
    /// 只能表达真实终态，在途尝试须保持待确认，用户稍后再核对/收尾后人工继续
    /// 仍可用）。
    WriteRightObtained { view: CodexActionView },
    /// 本次成功：原动作定格（Unknown 事实保持/补齐）+ 写出权撤销 + 屏障解除 +
    /// 后继行登记（queued），全部同一事务。`thread_id` 供调用方清内存 Turn 限制。
    Resumed {
        view: CodexActionView,
        successor_action_id: String,
        thread_id: String,
    },
    /// 不存在（HTTP 404，不给存在性预言机之外的语义）。
    NotFound,
    /// 原动作仍 queued → 走既有撤回（HTTP 409 `queued_use_retract`）。
    Queued { view: CodexActionView },
    /// 正文与原动作 payload 不符（HTTP 409 `manual_resume_text_mismatch`；
    /// 「同 ID 异载荷拒绝」的人工继续面）。
    TextMismatch { view: CodexActionView },
}

fn db_err(e: rusqlite::Error) -> StoreError {
    StoreError::Database(e.to_string())
}

/// B-R2：Stop 写点统一收尾——写+同连接读回成功 → 提交两项完整事实；
/// 失败 → 保守 Unknown（不假恢复）。value = 各写点既有返回值语义。
fn finish_stop_write<T>(
    ticket: Option<(
        std::sync::Arc<crate::services::codex_question_skip::live::QuestionSkipLive>,
        crate::services::codex_question_skip::live::FactUpdate,
    )>,
    result: Result<(T, bool, bool), StoreError>,
) -> Result<T, StoreError> {
    match result {
        Ok((value, running, persistent)) => {
            if let Some((live, update)) = ticket {
                let _ = live.finish_gate_change(
                    update,
                    Ok(LiveFact::Stop {
                        running: Some(running),
                        persistent: Some(persistent),
                    }),
                );
            }
            Ok(value)
        }
        Err(e) => {
            if let Some((live, update)) = ticket {
                let _ = live.finish_gate_change(update, Err(LiveRefusal::Unknown));
            }
            Err(e)
        }
    }
}

impl ActionStore {
    /// 构造并执行启动恢复：reserved → unknown（writer 已接手而进程消失 = 投递结果
    /// 未知，绝不回 queued）；queued 行不受影响，仍按序可发。
    /// PR #165 复审 Important：启动恢复时同跑一轮终态行保留清理（墓碑化，批量分批，
    /// 快 SQL；超期存量由后续周期对账逐轮收敛）。
    pub fn new(store: DeviceStore) -> Self {
        let s = Self {
            store,
            question_skip_live: std::sync::OnceLock::new(),
            stop_facts_gate_lock: std::sync::Mutex::new(()),
            auto_relay_changes: tokio::sync::watch::channel(0).0,
        };
        match s.recover_reserved() {
            Ok(0) => {}
            Ok(n) => log::warn!("codex_actions: 启动恢复 {n} 条 reserved 动作为 unknown"),
            Err(e) => log::error!("codex_actions: 启动恢复失败: {e}"),
        }
        if let Err(e) = s.clear_accepted_priority_holds(None) {
            log::error!("codex_actions: 启动清理已受理动作的插队暂停失败: {e}");
        }
        let tombstoned = s.tombstone_expired_terminal();
        if tombstoned > 0 {
            log::info!("codex_actions: 启动墓碑化 {tombstoned} 条超期终态行（行保留，重载荷清空）");
        }
        s
    }

    /// B2 事实初装载读取面：底层 [`DeviceStore`] 只读访问（remote 装配初装载
    /// Device/Claims/Stop 持久事实用；写路径仍走 ActionStore 自有方法，不经此面）。
    pub fn device_store(&self) -> &DeviceStore {
        &self.store
    }

    pub(crate) fn uia_write_permit_gate(&self) -> std::sync::Arc<std::sync::RwLock<()>> {
        self.store.uia_write_permit_gate()
    }

    /// Source/live 门禁装配点：hub 用同一份 `Arc<QuestionSkipLive>` 注入本 store
    /// 与 adapter（合同 §1：adapter / ActionStore / hub 的失效接点共享一份）。
    pub(crate) fn set_question_skip_live(&self, live: std::sync::Arc<QuestionSkipLive>) {
        let _ = self.question_skip_live.set(live);
    }

    /// 只读 claim 装载（合同 §6）：复用 DAO `question_claim_conn`；读取仅用于
    /// 装载 Claims 持久层事实，**不在 final 调用**。Ok(None) = 已知无行。
    pub fn question_claim(
        &self,
        thread_id: &str,
        question_key: &str,
    ) -> Result<Option<(String, String)>, StoreError> {
        self.with(|c| {
            crate::database::dao::codex_interactions::question_claim_conn(
                c,
                thread_id,
                question_key,
            )
            .map_err(db_err)
        })
    }

    /// Claims 持久层写票（修复合同 §2）：生产写入口走 typed
    /// `begin_claims_change`（Persistent + 权威 Keys/Full）；begin 发生在等待 DB
    /// 之前（失效先行，不能因 SQL 未开始而暂时视为 clear）。finish 必须仍在
    /// **原连接闭包内**调用（同层同 key 旧写不能晚到覆盖新写）。
    fn begin_persistent_claims(&self, thread_id: &str, scope: ClaimsScope) -> Option<ClaimsUpdate> {
        let live = self.question_skip_live.get()?.clone();
        let key = crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: thread_id.to_string(),
        };
        live.begin_claims_change(&key, ClaimsLayer::Persistent, scope)
            .ok()
    }

    /// Stop 持久屏障接点内部件：begin（stop 准备先失效）→ 调用方写 pause/stop
    /// → finish 按真实结果提交。running 层（停止操作在途与否）不在此装载，
    /// 保持 None = 未知（recheck 需两层已知 clear 才放行）。
    fn begin_stop_ticket(
        &self,
        key: &ThreadKey,
    ) -> Option<(std::sync::Arc<QuestionSkipLive>, FactUpdate)> {
        let live = self.question_skip_live.get()?;
        let update = live
            .begin_gate_change(LiveFactKey::Stop(key.clone()))
            .ok()?;
        Some((live.clone(), update))
    }

    /// B-R2 复审：Stop 临界区门（写点与装载共用；持锁覆盖 begin→写→finish 全段）。
    pub(crate) fn stop_facts_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.stop_facts_gate_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// B-R2 复审：装载侧入口（传 &Mutex 给共用装载体；锁在 Stop 段内获取）。
    pub(crate) fn stop_facts_gate_mutex(&self) -> &std::sync::Mutex<()> {
        &self.stop_facts_gate_lock
    }

    /// B-R2：动作行 → 所属 ThreadKey（StopAttempt 写点回读线程；行不在账 = None）。
    fn action_thread(&self, action_id: &str) -> Result<Option<ThreadKey>, StoreError> {
        self.with(|c| {
            crate::database::dao::codex_actions::action_thread_conn(c, action_id)
                .map(|t| {
                    t.map(|tid| crate::services::codex_desktop_ipc::types::ThreadKey {
                        host_id: "local".into(),
                        thread_id: tid,
                    })
                })
                .map_err(db_err)
        })
    }

    /// 单次 `DeviceStore::with()`（不可重入；闭包内完成全部 SQL，不跨 await）。
    fn with<R>(
        &self,
        f: impl FnOnce(&Connection) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.store.with(f)
    }

    /// T08：在**本 store 的库**上执行设置读写（与动作账本/适配器同一 DB；不碰全局
    /// 单例——测试注入的 store 与生产 DeviceStore 走同一路径）。
    pub fn with_settings<R>(&self, f: impl FnOnce(&Connection) -> R) -> Result<R, StoreError> {
        self.with(|conn| Ok(f(conn)))
    }

    /// 登记动作（幂等）：同 action_id 且 device/thread/kind/requestKey/token/payload
    /// 全同 → 返回既有视图（原状态）；任一不同 → `Conflict`（零新增写入）。同时生成
    /// 并持久化 client_message_id（重试同 action 不换新 id）。
    pub fn register(
        &self,
        ctx: &ActionContext,
        kind: ActionKind,
        request_key: Option<&str>,
        context_token: Option<&str>,
        payload_hash: &str,
        raw_text: Option<&str>,
    ) -> Result<CodexActionView, StoreError> {
        self.register_signed(
            ctx,
            kind,
            request_key,
            context_token,
            payload_hash,
            raw_text,
            None,
        )
    }

    /// 带签名冻结值的登记（生产 router 使用；旧 6 参入口保留给既有测试）。
    #[allow(clippy::too_many_arguments)]
    pub fn register_signed(
        &self,
        ctx: &ActionContext,
        kind: ActionKind,
        request_key: Option<&str>,
        context_token: Option<&str>,
        payload_hash: &str,
        raw_text: Option<&str>,
        signature_applied: Option<bool>,
    ) -> Result<CodexActionView, StoreError> {
        let client_message_id = new_uuid();
        let thread_id = ctx.key.thread_id.clone();
        let device_id = ctx.device_id.clone();
        let action_id = ctx.action_id.clone();
        let device_name = ctx.device_name.clone();
        let kind_s = kind_str(kind);
        self.with(move |c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)
                    .map_err(db_err)?;
            let c = &tx;
            if let Some(existing) = dao::get_row(c, &action_id).map_err(db_err)? {
                let same = existing.device_id == device_id
                    && existing.thread_id == thread_id
                    && existing.kind == kind_s
                    && existing.payload_hash == payload_hash
                    && existing.request_key.as_deref() == request_key
                    && existing.context_token.as_deref() == context_token;
                if !same {
                    return Err(StoreError::Conflict);
                }
                return view_of(c, existing).map_err(db_err);
            }
            let blocked = kind == ActionKind::Send
                && dao::has_uia_fence_conn(c, &thread_id).map_err(db_err)?;
            // T2-3：原生队列未决动作同样拦截 IPC 入队（跨通道 fence 并联；
            // 同 UIA 语义——在册即不再接力，避免跨通道重复投递）。
            let nq_blocked = kind == ActionKind::Send
                && !blocked
                && dao::has_native_queue_fence_conn(c, &thread_id).map_err(db_err)?;
            let blocked = blocked || nq_blocked;
            let row = dao::insert_action_conn_signed(
                c,
                &action_id,
                &device_id,
                &device_name,
                &thread_id,
                kind_s,
                request_key,
                context_token,
                payload_hash,
                if blocked { None } else { raw_text },
                signature_applied,
                &client_message_id,
                now_ms(),
            )
            .map_err(db_err)?;
            let row = if blocked {
                let receipt = ActionReceipt {
                    action_id: action_id.clone(),
                    delivery: crate::services::codex_desktop_ipc::types::Delivery::NotSent,
                    route: ControlRoute::None,
                    turn_id: None,
                    envelope_id: None,
                    reason_code: Some(
                        if nq_blocked {
                            "nq_action_unresolved"
                        } else {
                            "uia_action_unresolved"
                        }
                        .into(),
                    ),
                };
                if !dao::finish_queued_refusal_conn(c, &receipt, now_ms()).map_err(db_err)? {
                    return Err(StoreError::Conflict);
                }
                dao::get_row(c, &action_id)
                    .map_err(db_err)?
                    .ok_or(StoreError::Conflict)?
            } else {
                row
            };
            let view = view_of(c, row).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(view)
        })
    }

    /// **登记 + 立即冻结通道**（单事务；AX 通道用）。
    ///
    /// `queued` 语义是「零副作用可重来」。AX 通道登记即意味着"确定要发"，
    /// 不能留下可被当作没发生的 queued 行（见 `insert_reserved_conn_signed` 文档）。
    /// 返回 `None` 表示同 ID 已存在（调用方按 `Duplicate` 处理，绝不覆盖）。
    pub fn register_reserved(
        &self,
        ctx: &ActionContext,
        kind: ActionKind,
        payload_hash: &str,
        route: ControlRoute,
    ) -> Result<Option<CodexActionView>, StoreError> {
        let client_message_id = new_uuid();
        let action_id = ctx.action_id.clone();
        let device_id = ctx.device_id.clone();
        let device_name = ctx.device_name.clone();
        let thread_id = ctx.key.thread_id.clone();
        let kind_s = kind_str(kind);
        let payload_hash = payload_hash.to_string();
        self.with(move |c| {
            let row = dao::insert_reserved_conn_signed(
                c,
                &action_id,
                &device_id,
                &device_name,
                &thread_id,
                kind_s,
                None,
                None,
                &payload_hash,
                None,
                None,
                &client_message_id,
                route,
                now_ms(),
            )
            .map_err(db_err)?;
            match row {
                Some(row) => view_of(c, row).map(Some).map_err(db_err),
                None => Ok(None),
            }
        })
    }

    /// FIFO 队首（seq 升序），供重启后调度取得全部发送输入。
    pub fn next_queued(&self, key: &ThreadKey) -> Result<Option<QueuedAction>, StoreError> {
        self.queued_head(key, false)
    }

    pub(crate) fn next_auto_relay_head(
        &self,
        key: &ThreadKey,
    ) -> Result<Option<QueuedAction>, StoreError> {
        self.queued_head(key, true)
    }

    fn queued_head(
        &self,
        key: &ThreadKey,
        block_reserved: bool,
    ) -> Result<Option<QueuedAction>, StoreError> {
        self.with(|c| {
            let Some(row) =
                dao::next_queued_conn(c, &key.thread_id, block_reserved).map_err(db_err)?
            else {
                return Ok(None);
            };
            Ok(Some(queued_action_of(row)?))
        })
    }

    /// 按 action_id 读取单条 queued 行（S2 一次性越队：绕过 FIFO 队首直接派发
    /// 授权动作时取得其发送输入）。非 queued / 不存在 → None（越队只对刚登记的
    /// queued 行有意义）。
    pub fn queued_action_by_id(&self, action_id: &str) -> Result<Option<QueuedAction>, StoreError> {
        self.with(|c| {
            let Some(row) = dao::get_row(c, action_id).map_err(db_err)? else {
                return Ok(None);
            };
            if row.state != ActionState::Queued {
                return Ok(None);
            }
            Ok(Some(queued_action_of(row)?))
        })
    }

    /// CAS queued→reserved（与审计起始行同事务；DB 失败零投递）。false = CAS 失败
    /// （已撤/已派发），绝不覆盖既有状态。
    pub fn reserve(&self, action_id: &str, route: ControlRoute) -> Result<bool, StoreError> {
        self.with(|c| dao::reserve_conn(c, action_id, route, now_ms()).map_err(db_err))
    }

    /// 路径与效果只由本次 reserve 胜者冻结，不在 CAS 前改写已有动作。
    pub(crate) fn reserve_async_answer(
        &self,
        action_id: &str,
        route: AsyncAnswerRoute,
        target: Option<&ObservedTarget>,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            dao::reserve_async_answer_conn(c, action_id, route, target, now_ms()).map_err(db_err)
        })
    }

    pub(crate) fn is_active_async_answer(&self, action_id: &str) -> Result<bool, StoreError> {
        self.with(|c| {
            let row = dao::get_row(c, action_id)
                .map_err(db_err)?
                .ok_or(StoreError::Conflict)?;
            Ok(row.is_active_async_answer())
        })
    }

    /// **历史兼容（D24 起新自动派发不再调用）**：旧版本自然空闲/明确恢复时一次
    /// 原子领取并冻结普通消息批次。保留该入口只为旧版本已写下的合发批次事实、
    /// 回执核对与回归取证；新接力每回合只走单条 [`Self::reserve`]。
    pub fn reserve_send_batch(&self, action_id: &str) -> Result<Option<String>, StoreError> {
        self.with(|c| dao::reserve_send_batch_conn(c, action_id, now_ms()).map_err(db_err))
    }

    /// 核对/人工继续必须沿同一 start-turn 的 canonical action 操作。
    pub fn canonical_batch_action_id(&self, action_id: &str) -> Result<String, StoreError> {
        self.with(|c| {
            c.query_row(
                "SELECT leader_id FROM codex_send_batch_members WHERE member_id=?1",
                [action_id],
                |r| r.get(0),
            )
            .optional()
            .map(|id| id.unwrap_or_else(|| action_id.to_string()))
            .map_err(db_err)
        })
    }

    /// 人工继续的正文校验使用整个冻结批次，不能只重投其中一员。
    pub fn batch_wire_text(&self, action_id: &str) -> Result<Option<String>, StoreError> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT m.wire_text FROM codex_send_batch_members m JOIN codex_actions a ON a.action_id=m.member_id WHERE m.leader_id=?1 ORDER BY a.seq").map_err(db_err)?;
            let texts = stmt.query_map([action_id], |r| r.get::<_, String>(0)).map_err(db_err)?.collect::<Result<Vec<_>,_>>().map_err(db_err)?;
            Ok((!texts.is_empty()).then(|| texts.join("\n\n")))
        })
    }

    /// S2：入队前拒绝落账（queued → rejected CAS；写尝试未开始）。false = 已离开
    /// queued（竞态），不覆盖。
    pub fn finish_queued_refusal(&self, receipt: &ActionReceipt) -> Result<bool, StoreError> {
        self.with(|c| dao::finish_queued_refusal_conn(c, receipt, now_ms()).map_err(db_err))
    }

    /// 仅仍持有屏障的 UIA 动作可以持久推进写入阶段。
    #[cfg(windows)]
    #[allow(dead_code)]
    pub(crate) fn advance_uia_phase(
        &self,
        action_id: &str,
        previous: &str,
        next: &str,
    ) -> Result<UiaPhaseAdvance, StoreError> {
        self.advance_uia_phase_with_evidence(action_id, previous, next, None)
    }

    /// 提交前持久冻结原动作的正式历史水位、代际和精确载荷摘要。
    #[cfg(windows)]
    #[allow(dead_code)]
    pub(crate) fn advance_uia_submit_with_evidence(
        &self,
        action_id: &str,
        evidence_json: &str,
    ) -> Result<UiaPhaseAdvance, StoreError> {
        self.advance_uia_phase_with_evidence(
            action_id,
            "filled",
            "about_to_submit",
            Some(evidence_json),
        )
    }

    #[cfg(windows)]
    fn advance_uia_phase_with_evidence(
        &self,
        action_id: &str,
        previous: &str,
        next: &str,
        evidence: Option<&str>,
    ) -> Result<UiaPhaseAdvance, StoreError> {
        self.with(|c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)
                    .map_err(db_err)?;
            if matches!(
                next,
                "navigated" | "about_to_fill" | "about_to_submit" | "submit_attempted"
            ) {
                let Some(action) = dao::get_row(&tx, action_id).map_err(db_err)? else {
                    return Ok(UiaPhaseAdvance::Stale);
                };
                let device = tx
                    .query_row(
                        "SELECT revoked, last_seen_at FROM remote_devices WHERE id = ?1",
                        [&action.device_id],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                    )
                    .optional()
                    .map_err(db_err)?;
                if !device.is_some_and(|(revoked, seen)| {
                    revoked == 0 && now_ms().saturating_sub(seen) <= pairing::DEVICE_TTL_MS
                }) {
                    return Ok(UiaPhaseAdvance::Refused("device_revoked"));
                }
                let paused = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM codex_queue_pause WHERE thread_id = ?1)",
                        [&action.thread_id],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(db_err)?;
                if paused {
                    return Ok(UiaPhaseAdvance::Refused("uia_queue_paused"));
                }
            }
            let updated = tx
                .execute(
                    "UPDATE codex_uia_action_phase SET phase = ?3
                 WHERE action_id = ?1 AND phase = ?2 AND EXISTS (
                     SELECT 1 FROM codex_actions WHERE action_id = ?1
                     AND route = 'desktop_uia' AND state = 'reserved'
                     AND compat_outstanding = 1 AND barrier_force_released_at IS NULL)",
                    rusqlite::params![action_id, previous, next],
                )
                .map_err(db_err)?;
            if let Some(json) = evidence.filter(|_| updated == 1) {
                tx.execute(
                    "INSERT INTO codex_uia_submit_evidence(action_id,evidence_json) VALUES (?1,?2)",
                    rusqlite::params![action_id, json],
                )
                .map_err(db_err)?;
            }
            if updated == 1 && next == "navigated" {
                tx.execute(
                    "INSERT INTO codex_uia_navigation_attempt(action_id) VALUES (?1)",
                    [action_id],
                )
                .map_err(db_err)?;
            }
            tx.commit().map_err(db_err)?;
            Ok(if updated == 1 {
                UiaPhaseAdvance::Advanced
            } else {
                UiaPhaseAdvance::Stale
            })
        })
    }

    /// F0：在调用 `SetForegroundWindow` **之前**持久记录「可能已置前」。
    ///
    /// 同一事务内复核共享写权/设备/暂停三项资格；只有成功插入并提交的一方
    /// 可以继续调用置前。已存在记录、资格失效或落库失败都返回 false，调用方
    /// 必须零置前退出。`attempted_at` 只是事实时间，不表示置前成功。
    #[cfg(windows)]
    #[allow(dead_code)]
    pub(crate) fn record_uia_foreground_attempt(
        &self,
        action_id: &str,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)
                    .map_err(db_err)?;
            let now = now_ms();
            let eligible: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM codex_actions a \
                     WHERE a.action_id = ?1 AND a.route = 'desktop_uia' AND a.kind = 'send' \
                     AND a.state = 'reserved' AND a.compat_outstanding = 1 \
                     AND a.barrier_force_released_at IS NULL \
                     AND EXISTS(SELECT 1 FROM remote_devices d WHERE d.id = a.device_id \
                         AND d.revoked = 0 AND ?2 - d.last_seen_at <= ?3) \
                     AND NOT EXISTS(SELECT 1 FROM codex_queue_pause p \
                         WHERE p.thread_id = a.thread_id))",
                    rusqlite::params![action_id, now, pairing::DEVICE_TTL_MS],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(db_err)?;
            if !eligible {
                return Ok(false);
            }
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO codex_uia_foreground_attempt \
                     (action_id, attempted_at) VALUES (?1, ?2)",
                    rusqlite::params![action_id, now],
                )
                .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(inserted == 1)
        })
    }

    /// 登记失败后：该线程是否已被其它 reserved/屏障动作占用。
    ///
    /// 与 `register_reserved` 的拒绝条件同源，用于区分“线程被 IPC 占用”
    /// 与“账本存储错误”，避免把前者折叠成普通重复动作。
    #[cfg(windows)]
    #[allow(dead_code)]
    pub(crate) fn uia_thread_occupied(&self, thread_id: &str) -> Result<bool, StoreError> {
        self.with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM codex_actions WHERE thread_id = ?1 \
                 AND (state = 'reserved' OR (compat_outstanding = 1 \
                 AND barrier_force_released_at IS NULL)))",
                [thread_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(db_err)
        })
    }

    /// 读 UIA 动作的持久阶段（`registered`/`navigated`/...）。
    ///
    /// 重放/重复登记必须按**阶段表**回答，不能只看 `state='reserved'` 就猜
    /// “可能已提交”。读失败按 `Err` 传播，调用方保持未知。
    #[cfg(windows)]
    #[allow(dead_code)]
    pub(crate) fn uia_phase(&self, action_id: &str) -> Result<Option<String>, StoreError> {
        self.with(|c| {
            c.query_row(
                "SELECT phase FROM codex_uia_action_phase WHERE action_id = ?1",
                [action_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)
        })
    }

    /// T1 末端写许可（T4 4.3）：耗时 UIA 扫描结束后、底层写调用前的最后复核。
    ///
    /// 单条只读查询（无写事务）：设备有效、原动作仍属主且占屏障、线程未暂停。
    /// `Err(code)` 时调用方必须让对应底层调用为零；许可可能被 Invoke 前一刻的
    /// 吊销/暂停改变，因此只在最终边界调用，不用早期查询代替。
    #[cfg(windows)]
    #[allow(dead_code)]
    pub(crate) fn uia_final_write_permit(
        &self,
        action_id: &str,
        device_id: &str,
        thread_id: &str,
    ) -> Result<(), &'static str> {
        self.with(|c| {
            dao::uia_final_write_permit_conn(c, action_id, device_id, thread_id, now_ms())
                .map_err(db_err)
        })
        .unwrap_or(Err("uia_ledger_unavailable"))
    }

    /// 落账回执（仅 reserved 可落账；重复 finish = `Conflict`）。NotSent 同事务清
    /// compat fence（零投递动作没有 Turn，不等待 Turn 结束）。
    pub fn finish(&self, receipt: &ActionReceipt) -> Result<(), StoreError> {
        self.with(|c| dao::finish_conn(c, receipt, now_ms()).map_err(db_err))
    }

    /// 与 NotSent 回执原子添加「已证未改稿」的事实，不回退曾到达的尝试边界。
    #[cfg(windows)]
    #[allow(dead_code)]
    pub(crate) fn finish_uia_pre_side_effect(
        &self,
        receipt: &ActionReceipt,
        final_phase: &str,
    ) -> Result<(), StoreError> {
        self.with(|c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)
                    .map_err(db_err)?;
            dao::finish_conn(&tx, receipt, now_ms()).map_err(db_err)?;
            tx.execute(
                "INSERT INTO codex_uia_not_edited(action_id,navigation_may_have_occurred) VALUES (?1,?2)",
                rusqlite::params![receipt.action_id, final_phase == "navigated"],
            ).map_err(db_err)?;
            tx.commit().map_err(db_err)
        })
    }

    /// 写前忙回队（reserved→queued，恢复 wire 文本；CAS 失败返回 false）。
    pub fn requeue_after_busy(
        &self,
        action_id: &str,
        wire_text: &str,
        signature_applied: bool,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            dao::requeue_after_busy_conn(c, action_id, wire_text, signature_applied, now_ms())
                .map_err(db_err)
        })
    }

    /// C03：写入**持久零写证据**（writer 已证实首字节前退出）——回队事务前先落库，
    /// 回队 UPDATE 单独失败/进程退出时重启仍可凭证据恢复原待发项（seq 不变）。
    pub fn mark_zero_write(&self, action_id: &str, reason: &str) -> Result<bool, StoreError> {
        self.with(|c| dao::mark_zero_write_conn(c, action_id, reason, now_ms()).map_err(db_err))
    }

    /// C03：凭持久零写证据把 reserved 恢复为 queued（原 FIFO seq 不变）。缺证据/
    /// 缺冻结原文 → false（保守保持 reserved）。
    pub fn restore_zero_write(&self, action_id: &str) -> Result<bool, StoreError> {
        self.with(|c| dao::restore_zero_write_conn(c, action_id, now_ms()).map_err(db_err))
    }

    /// S3：迟到证据归账（reserved/unknown → 真实终态的单次 CAS；已终态 = false，
    /// 同一证据只收敛一次）。消费方：派发任务的迟到等待 + 调度循环对账兜底。
    pub fn finish_late_result(&self, receipt: &ActionReceipt) -> Result<bool, StoreError> {
        self.with(|c| dao::finish_late_result_conn(c, receipt, now_ms()).map_err(db_err))
    }

    /// 正式回显确认送达。`Some(true)` 表示持久屏障在册，可以向原 owner 补绑。
    pub(crate) fn finish_formal_echo(
        &self,
        receipt: &ActionReceipt,
        thread_id: &str,
        client_message_id: &str,
        allow_reserved: bool,
    ) -> Result<Option<bool>, StoreError> {
        self.with(|c| {
            dao::finish_formal_echo_conn(
                c,
                receipt,
                thread_id,
                client_message_id,
                allow_reserved,
                now_ms(),
            )
            .map_err(db_err)
        })
    }

    // ---- S4：人工继续 / 派发权撤销 / 补绑 ----

    /// 读派发权撤销标记（写出边界检查：旧派发任务在真正 start-turn 前必查）。
    pub fn has_write_revoke(&self, action_id: &str) -> bool {
        self.with(|c| dao::has_write_revoke_conn(c, action_id).map_err(db_err))
            .unwrap_or(false)
    }

    /// 人工继续撤销臂的定格落账（T 写出边界观察到撤销标记时；不写帧、不置屏障）。
    pub fn finish_manual_resume_unknown(
        &self,
        receipt: &ActionReceipt,
    ) -> Result<bool, StoreError> {
        self.with(|c| dao::finish_manual_resume_unknown_conn(c, receipt, now_ms()).map_err(db_err))
    }

    /// S4 补绑：accepted 且屏障在册但缺 turnId 的行，经正式 userMessage 回显找到
    /// Turn 后补绑 Turn 身份（只补绑定槽位，不改写已受理事实）。false = 已绑定 /
    /// 无屏障 / 已人工解除。
    pub fn rebind_turn(&self, action_id: &str, turn_id: &str) -> Result<bool, StoreError> {
        self.with(|c| dao::rebind_turn_conn(c, action_id, turn_id, now_ms()).map_err(db_err))
    }

    /// H05：落账与同题占用**同一事务**结算（崩溃不留半状态）。
    pub fn finish_and_settle_claim(
        &self,
        receipt: &ActionReceipt,
        turn_id: Option<&str>,
    ) -> Result<(), StoreError> {
        self.with(|c| {
            crate::database::dao::codex_actions::finish_and_settle_claim_conn(
                c,
                receipt,
                turn_id,
                now_ms(),
            )
            .map_err(db_err)
        })
    }

    /// H01：把**原动作捕获**的效果目标绑定到动作行（register 后、派发前）。
    pub fn bind_effect_target(
        &self,
        action_id: &str,
        target: &crate::services::codex_desktop_ipc::capability::ObservedTarget,
    ) -> bool {
        self.with(|c| {
            crate::database::dao::codex_actions::bind_effect_target_conn(
                c,
                action_id,
                &target.probe_key,
                &target.package_sha256,
                crate::services::codex_desktop_ipc::capability::CONTRACT_RULE_VERSION,
            )
            .map_err(db_err)
        })
        .unwrap_or(false)
    }

    /// H01：**按原动作归属**结算一次成功证据（同事务写成功表 + 清归属）。
    ///
    /// 不读取“当前目标”——只看动作行在准备时捕获的目标；没有绑定 → None（不猜）。
    pub fn settle_confirmed_effect(
        &self,
        action_id: &str,
    ) -> Option<crate::services::codex_desktop_ipc::capability::CodexOperation> {
        use crate::services::codex_desktop_ipc::capability::CodexOperation;
        self.with(|c| {
            let Some(row) = dao::get_row(c, action_id).map_err(db_err)? else {
                return Ok(None);
            };
            if row.is_active_async_answer() {
                // 运行中答案本批不登记 observed success，残留目标也不能借 kind 记成 idle。
                dao::clear_effect_target_conn(c, action_id).map_err(db_err)?;
                return Ok(None);
            }
            let target = crate::database::dao::codex_actions::take_effect_target_conn(c, action_id)
                .map_err(db_err)?;
            let Some((probe_key, package_sha256, rule_version)) = target else {
                return Ok(None);
            };
            let kind: String = c
                .query_row(
                    "SELECT kind FROM codex_actions WHERE action_id = ?1",
                    [action_id],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            let operation = match kind.as_str() {
                "command_approval" => CodexOperation::CommandApproval,
                "file_change_approval" => CodexOperation::FileChangeApproval,
                "user_input" => CodexOperation::BlockingInput,
                "async_question" => CodexOperation::AsyncAnswerIdle,
                "send" => CodexOperation::Send,
                _ => return Ok(None),
            };
            let tx = c.unchecked_transaction().map_err(db_err)?;
            crate::database::dao::codex_ipc_probe::record_operation_success_conn(
                &tx,
                &probe_key,
                &package_sha256,
                operation.as_str(),
                rule_version,
                now_ms(),
            )
            .map_err(db_err)?;
            crate::database::dao::codex_actions::clear_effect_target_conn(&tx, action_id)
                .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(Some(operation))
        })
        .ok()
        .flatten()
    }

    /// R02：同题持久排他占用（跨 actionId／设备／重启的唯一裁决点）。
    /// B05：同组多题一次占用（整组事务；任何一题被别端解决/占用 → 整组拒绝）。
    pub fn question_keys_for_action(&self, action_id: &str) -> Result<Vec<String>, StoreError> {
        self.with(|c| {
            crate::database::dao::codex_interactions::question_keys_for_action_conn(c, action_id)
                .map_err(db_err)
        })
    }

    /// G05：既有动作身份（不按设备过滤）——复用 ID 前必须先核设备/线程/载荷。
    pub fn action_identity(
        &self,
        action_id: &str,
    ) -> Option<(String, String, String, ActionSnapshot)> {
        self.with(|c| {
            let row = dao::get_row(c, action_id).map_err(db_err)?;
            Ok(row.map(|row| {
                (
                    row.device_id,
                    row.thread_id,
                    row.payload_hash.clone(),
                    ActionSnapshot {
                        request_key: row.request_key,
                        context_token: row.context_token,
                        kind: row.kind,
                        payload_hash: row.payload_hash,
                        receipt: row.receipt,
                        state: row.state,
                        route: row.route,
                    },
                )
            }))
        })
        .ok()
        .flatten()
    }

    /// G05：按本次新增 keys 收尾占用（不按 action_id 全量清扫）。
    pub fn settle_group_claim_keys(
        &self,
        thread_id: &str,
        action_id: &str,
        claim_owner: &str,
        question_keys: &[String],
        delivery: &str,
    ) -> Result<(), StoreError> {
        self.with(|c| {
            crate::database::dao::codex_interactions::settle_group_claim_keys_conn(
                c,
                thread_id,
                action_id,
                claim_owner,
                question_keys,
                delivery,
                now_ms(),
            )
            .map_err(db_err)
        })
    }

    pub fn claim_question_group(
        &self,
        thread_id: &str,
        action_id: &str,
        claim_owner: &str,
        entries: &[crate::database::dao::codex_interactions::GroupClaimEntry<'_>],
        facts: &crate::database::dao::codex_interactions::ClaimFacts<'_>,
    ) -> Result<crate::database::dao::codex_interactions::GroupClaimOutcome, StoreError> {
        // Source/live（修复合同 §2）：写事务前 begin Persistent Keys 更新（授权窗
        // = 全部 entry keys）；事务后**在同一原连接内**对全部 scope keys 读
        // question_claim_conn 真实行再 finish（Occupied/Answered 的部分结果不得
        // 覆盖未观察 entry 的既有 blocker——如 qA；scope key 真实无行才已证空）。
        let live = self.question_skip_live.get().cloned();
        let scope_keys: Vec<String> = entries
            .iter()
            .map(|entry| entry.question_key.to_string())
            .collect();
        let ticket = live.as_ref().and_then(|_live| {
            self.begin_persistent_claims(thread_id, ClaimsScope::Keys(scope_keys))
        });
        let result = self.with(|c| {
            let result = crate::database::dao::codex_interactions::claim_question_group_conn(
                c,
                thread_id,
                action_id,
                claim_owner,
                entries,
                &crate::database::dao::codex_interactions::ClaimFacts {
                    now_ms: now_ms(),
                    ..*facts
                },
            )
            .map_err(db_err);
            if let (Some(live), Some(update)) = (live.as_ref(), ticket) {
                let observed = match &result {
                    Ok(_) => {
                        // 同连接全 scope 真实读：无行 = 已证空（不入 observed），
                        // 有行按真实状态记账；读失败 = 该范围保守 Unknown。
                        let mut observed: Result<Vec<Claim>, LiveRefusal> = Ok(Vec::new());
                        for entry in entries {
                            if observed.is_err() {
                                break;
                            }
                            match crate::database::dao::codex_interactions::question_claim_conn(
                                c,
                                thread_id,
                                entry.question_key,
                            ) {
                                Ok(None) => {}
                                Ok(Some((row_action, state))) => {
                                    if let Ok(claims) = observed.as_mut() {
                                        claims.push(Claim {
                                            question_key: entry.question_key.to_string(),
                                            action_id: Some(row_action),
                                            kind: match state.as_str() {
                                                "answered" => ClaimKind::Answered,
                                                "unknown" => ClaimKind::Unknown,
                                                _ => ClaimKind::InFlight,
                                            },
                                        });
                                    }
                                }
                                Err(_) => observed = Err(LiveRefusal::Unknown),
                            }
                        }
                        observed
                    }
                    Err(_) => Err(LiveRefusal::Unknown),
                };
                let _ = live.finish_claims_change(update, observed);
            }
            result
        });
        result
    }

    pub fn claim_question(
        &self,
        thread_id: &str,
        question_key: &str,
        action_id: &str,
        claim_owner: &str,
        facts: &crate::database::dao::codex_interactions::ClaimFacts<'_>,
    ) -> Result<crate::database::dao::codex_interactions::QuestionClaim, StoreError> {
        // Source/live（修复合同 §2）：写事务前 begin Persistent Keys 更新；事务后
        // **仍持原连接**按实际结果提交权威 Keys（同层同 key 旧写不能晚到覆盖新写）。
        let live = self.question_skip_live.get().cloned();
        let ticket = live.as_ref().and_then(|_live| {
            self.begin_persistent_claims(
                thread_id,
                ClaimsScope::Keys(vec![question_key.to_string()]),
            )
        });
        let result = self.with(|c| {
            let result = crate::database::dao::codex_interactions::claim_question_conn(
                c,
                thread_id,
                question_key,
                action_id,
                claim_owner,
                &crate::database::dao::codex_interactions::ClaimFacts {
                    now_ms: now_ms(),
                    ..*facts
                },
            )
            .map_err(db_err);
            if let (Some(live), Some(update)) = (live.as_ref(), ticket) {
                let observed = match &result {
                    Ok(outcome) => {
                        let kind = match outcome {
                            crate::database::dao::codex_interactions::QuestionClaim::Claimed
                            | crate::database::dao::codex_interactions::QuestionClaim::AlreadyMine => {
                                ClaimKind::InFlight
                            }
                            crate::database::dao::codex_interactions::QuestionClaim::Occupied {
                                state,
                                ..
                            } => {
                                if state == "unknown" {
                                    ClaimKind::Unknown
                                } else {
                                    ClaimKind::InFlight
                                }
                            }
                            crate::database::dao::codex_interactions::QuestionClaim::Answered => {
                                ClaimKind::Answered
                            }
                        };
                        Ok(vec![Claim {
                            question_key: question_key.to_string(),
                            action_id: Some(action_id.to_string()),
                            kind,
                        }])
                    }
                    Err(_) => Err(LiveRefusal::Unknown),
                };
                let _ = live.finish_claims_change(update, observed);
            }
            result
        });
        result
    }

    /// R02：按动作终态收尾占用（见 DAO 规则）。Source/live（修复合同 §2）：写前
    /// begin Persistent Full 更新（DAO 按 action_id 收尾、结果不带权威 keys →
    /// 全范围保守 Unknown，不能恢复旧「无占位」）；仍在原连接闭包内 finish。
    pub fn settle_question_claim(&self, action_id: &str, delivery: &str) -> Result<(), StoreError> {
        let live = self.question_skip_live.get().cloned();
        let thread_hint = self.action_thread_and_cmid(action_id).map(|(t, _)| t);
        let ticket = thread_hint
            .as_deref()
            .and_then(|t| self.begin_persistent_claims(t, ClaimsScope::Full));
        let result = self.with(|c| {
            let result = crate::database::dao::codex_interactions::settle_question_claim_conn(
                c,
                action_id,
                delivery,
                now_ms(),
            )
            .map_err(db_err);
            // 终态收尾改变占用事实但无法在此取得完整权威 keys：一律保守 Unknown。
            if let (Some(live), Some(update)) = (live.as_ref(), ticket) {
                let _ = live.finish_claims_change(update, Err(LiveRefusal::Unknown));
            }
            result
        });
        result
    }

    /// 读动作的归属 thread 与正式消息身份（`client_message_id`）——S4 核对/人工继续
    /// 的输入缝（动作行无对外 thread/cmid 字段，经此单点读）。无行 → None。
    pub fn action_thread_and_cmid(&self, action_id: &str) -> Option<(String, String)> {
        self.with(|c| {
            let pair = c
                .query_row(
                    "SELECT thread_id, client_message_id FROM codex_actions WHERE action_id = ?1",
                    [action_id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(db_err)?;
            Ok(pair)
        })
        .ok()
        .flatten()
    }

    pub(crate) fn completion_source(
        &self,
        action_id: &str,
    ) -> Result<Option<dao::ActionRow>, StoreError> {
        self.with(|c| dao::get_row(c, action_id).map_err(db_err))
    }

    /// 与 [`Self::unknown_desktop_ipc_sends_for_thread`] 同形，但只取 **AX 通道**的动作。
    ///
    /// # 为什么必须分成两条
    ///
    /// AX 动作的 `state = 'unknown'` 含义与 IPC 不同：IPC 的 unknown 可能对应一个在飞的
    /// 信封与回合，可以由 IPC 侧的证据收敛；AX 没有信封、没有回合，只能靠
    /// 「消息是否出现 + 编辑器是否被消费」这两条只读观察收敛。
    /// 把两类混在一条查询里，会让任一方的恢复逻辑拿到不属于自己的动作。
    pub fn unknown_desktop_ax_sends_for_thread(
        &self,
        thread_id: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.with(|c| {
            let mut stmt = c
                .prepare(
                    "SELECT action_id, client_message_id FROM codex_actions \
                     WHERE thread_id = ?1 AND state = 'unknown' AND kind = 'send' \
                     AND route = 'desktop_ax' AND client_message_id != '' \
                     ORDER BY created_at, action_id",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([thread_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    /// T1（B6-01/X0）：归账候选——本线程**已实际派发**（有正式消息身份）且仍处
    /// Unknown 的普通 desktop_ipc 发送。只给正式回显归账用；`Reserved` 的自动
    /// 提权、运行中异步答题、其他 route/kind 均不在候选集。
    pub fn unknown_desktop_ipc_sends_for_thread(&self, thread_id: &str) -> Vec<(String, String)> {
        self.with(|c| {
            let mut stmt = c
                .prepare(
                    "SELECT action_id, client_message_id FROM codex_actions \
                     WHERE thread_id = ?1 AND state = 'unknown' AND kind = 'send' \
                     AND route = 'desktop_ipc' AND client_message_id != '' \
                     ORDER BY created_at, action_id",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([thread_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
        .unwrap_or_default()
    }

    /// 本线程**仍然武装着保守屏障**的未决发送（任何通道）。
    ///
    /// # 为什么不是"所有 unknown 行"
    ///
    /// `state='unknown'` 表达"投递结果不明"，但它**不等于**当前阻塞写入门。
    /// 产品既有的准入判据是 `compat_outstanding = 1`（见 `compat_fences_conn` 与
    /// `force_release_barrier_conn` 的 CAS 条件）：启动恢复产生的 unknown 行
    /// （`aborted_dispatch_unknown`）里，只有 `TURN_FENCE_ELIGIBLE` 的那部分才
    /// 置 1；其余是**已收敛的审计事实**，既有 IPC 路径不会再因它们拦新写入。
    ///
    /// AX 的跨通道屏障必须与这个口径**逐字一致**：若按"所有 unknown"拦，
    /// 会把历史残留当成活跃屏障，让会话永久不可写（实机：`hi` 线程有 3 条
    /// 2026-10-30/31 的恢复残留，其中 2 条 `compat_outstanding=0`）。
    pub fn armed_barriers_for_thread(&self, thread_id: &str) -> Result<Vec<String>, StoreError> {
        self.with(|c| {
            let mut stmt = c
                .prepare(
                    "SELECT action_id FROM codex_actions \
                     WHERE thread_id = ?1 AND compat_outstanding = 1 \
                     AND (state IN ('unknown', 'accepted') OR (route IN ('desktop_ax', 'desktop_uia') AND state = 'reserved')) \
                     AND barrier_force_released_at IS NULL ORDER BY seq ASC",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([thread_id], |r| r.get::<_, String>(0))
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            Ok(out)
        })
    }

    /// 读动作的持久 Turn 绑定槽位（`compat_turn_id`；核对 DTO 与 force-continue
    /// 前置判定的单点读）。无行 → None。
    pub fn bound_turn_id(&self, action_id: &str) -> Option<String> {
        self.with(|c| {
            c.query_row(
                "SELECT compat_turn_id FROM codex_actions WHERE action_id = ?1",
                [action_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .map_err(db_err)
        })
        .ok()
        .flatten()
    }

    /// R03 第 7 修轮：自动接力结果门的最近已派发 Turn 身份。与 compat fence
    /// 的在册状态解耦—— Failed/Interrupted 核销屏障后仍须保留结果闸，且只取
    /// 真正经 A 路写出的普通发送，避免历史未知屏障误冻新会话。
    pub(crate) fn latest_turn_bound_action(
        &self,
        key: &ThreadKey,
    ) -> Result<Option<String>, StoreError> {
        self.with(|c| {
            c.query_row(
                "SELECT compat_turn_id FROM codex_actions \
                 WHERE thread_id = ?1 AND kind = 'send' AND route = 'desktop_ipc' \
                   AND compat_turn_id IS NOT NULL \
                 ORDER BY seq DESC LIMIT 1",
                [&key.thread_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .map_err(db_err)
        })
    }

    /// S4 人工继续（设计 §6.2）：撤销旧动作尚未取得的首次写出权 + 解除屏障 +
    /// 建唯一后继，**同一持久事务**内一致完成（DAO 层定序保证中间态不可见）。
    ///
    /// * 文本核验：`text` 的 payload hash 必须与原动作一致（服务器权威——后继重发
    ///   的就是原消息；不符 = 同 ID 异载荷拒绝，零写入）；
    /// * 后继唯一：`codex_manual_resume` 主键 CAS（幂等重放/并发输家 →
    ///   [`ManualResume::AlreadyResumed`] 携既有后继）；
    /// * 派发权撤销：`codex_write_revoke` 单调标记，旧派发任务/重启恢复/迟到 HTTP
    ///   在写出边界（真正 start-turn 前）必查；
    /// * 旧动作定格：unknown 终态清屏障保事实；reserved 在飞 CAS 成 unknown
    ///   （结果不确定事实保持，绝不 NotSent/Cancelled）且不置屏障；
    /// * 复核期间已收敛 → [`ManualResume::Converged`]（返回最新状态，不建后继）。
    #[allow(clippy::too_many_arguments)]
    pub fn manual_resume(
        &self,
        old_action_id: &str,
        device_id: &str,
        device_name: &str,
        new_action_id: &str,
        text: &str,
        reason: Option<&str>,
    ) -> Result<ManualResume, StoreError> {
        // 后继载荷与 wire 在**服务层**组装（与 router.send_inner 同源规则）：
        // payload hash 按原文（thread 维度取自原动作行——权威比对在 DAO 事务内用
        // 事务内读到的行重做，这里只为取得 thread 维度）；wire 按登记时签名设置冻结。
        let old_thread = self.with(|c| {
            Ok::<_, StoreError>(
                dao::get_row(c, old_action_id)
                    .map_err(db_err)?
                    .map(|r| r.thread_id),
            )
        })?;
        let Some(old_thread) = old_thread else {
            return Ok(ManualResume::NotFound);
        };
        let hash = payload_hash(
            ActionKind::Send,
            &ThreadKey {
                host_id: "local".into(),
                thread_id: old_thread,
            },
            None,
            None,
            &ActionPayload::Text(text.to_string()),
        );
        // 签名开关在**登记时**读一次并冻结（与 send_inner 同源）；读失败按关闭处理。
        let signed = self.message_signature_enabled();
        let wire = compose_injection_flagged(device_name, text, signed);
        let permit_gate = self.uia_write_permit_gate();
        let permit_guard = permit_gate.write().unwrap_or_else(|e| e.into_inner());
        let dao_r = self.with(|c| {
            dao::manual_resume_conn(
                c,
                old_action_id,
                device_id,
                device_name,
                new_action_id,
                &hash,
                &wire,
                signed,
                reason,
                now_ms(),
            )
            .map_err(db_err)
        })?;
        drop(permit_guard);
        Ok(match dao_r {
            dao::ManualResumeDao::NotFound => ManualResume::NotFound,
            dao::ManualResumeDao::Converged(row) => ManualResume::Converged {
                view: self.with(|c| view_of(c, row).map_err(db_err))?,
            },
            dao::ManualResumeDao::AlreadyResumed(row, successor) => ManualResume::AlreadyResumed {
                view: self.with(|c| view_of(c, row).map_err(db_err))?,
                successor_action_id: successor,
            },
            dao::ManualResumeDao::WriteRightObtained(row) => ManualResume::WriteRightObtained {
                view: self.with(|c| view_of(c, row).map_err(db_err))?,
            },
            dao::ManualResumeDao::Resumed(row, thread_id) => ManualResume::Resumed {
                view: self.with(|c| view_of(c, row).map_err(db_err))?,
                successor_action_id: new_action_id.to_string(),
                thread_id,
            },
            dao::ManualResumeDao::Queued(row) => ManualResume::Queued {
                view: self.with(|c| view_of(c, row).map_err(db_err))?,
            },
            dao::ManualResumeDao::TextMismatch(row) => ManualResume::TextMismatch {
                view: self.with(|c| view_of(c, row).map_err(db_err))?,
            },
            dao::ManualResumeDao::Conflict => return Err(StoreError::Conflict),
        })
    }

    /// 落账回执**与** Turn 顺序屏障同一 UPDATE 原子持久化（2026-10-17 复审 C1.3）：
    /// A 路独立派发任务对 Accepted/UnknownDelivery 的唯一落账点——`turn_id` 有值绑
    /// Turn 身份，None 存保守屏障（unknown/缺 turnId），重启后限制同样保留。
    pub fn finish_with_turn_barrier(
        &self,
        receipt: &ActionReceipt,
        turn_id: Option<&str>,
    ) -> Result<(), StoreError> {
        self.with(|c| {
            dao::finish_with_turn_barrier_conn(c, receipt, turn_id, now_ms()).map_err(db_err)
        })
    }

    /// Task2：auto verified 屏障核销（证据 Turn 确认的完成事实；上层负责实际终态
    /// 证明）。单事务：唯一 verified 记录 + 清源运行屏障；`true` = 本次生效或幂等
    /// 复核同一事实，scope/证据冲突与非法入参为 `Err`。生产接线在 Task3/5。
    pub fn resolve_barrier_verified(
        &self,
        scope: &ThreadKey,
        source_action_id: &str,
        evidence_turn_id: &str,
        resolved_at: i64,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            dao::resolve_barrier_verified_conn(
                c,
                scope,
                source_action_id,
                evidence_turn_id,
                resolved_at,
            )
            .map_err(db_err)
        })
    }

    pub(crate) fn resolve_stopped_send_verified(
        &self,
        scope: &ThreadKey,
        source_action_id: &str,
        evidence_turn_id: &str,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            dao::resolve_stopped_send_verified_conn(
                c,
                scope,
                source_action_id,
                evidence_turn_id,
                now_ms(),
            )
            .map_err(db_err)
        })
    }

    /// Task4：读源动作的 `verified_complete` 核销记录（host / thread / evidence）。
    /// orphan book 对账输入缝：源 fence 已被核销事务消化时按记录事实条件补清旧
    /// book——`reason='verified_complete'` 钉死，显式接管记录（explicit_takeover）
    /// 绝不匹配。DB 错误上抛（对账侧保守不清、可重试）。crate 内对账缝，不入
    /// 公共 API。
    pub(crate) fn verified_complete_record(
        &self,
        source_action_id: &str,
    ) -> Result<Option<(String, String, String)>, StoreError> {
        self.with(|c| dao::verified_complete_record_conn(c, source_action_id).map_err(db_err))
    }

    /// Task2：显式强制插队接管。单事务：目标 queued→reserved + 对应 attempt 首次
    /// 授权消费 + explicit 记录；`true` 仅本次取得新派发权（重复/已消费 `false`，
    /// 事务回滚零效果）。不改源投递状态/暂停/其他 queue，不从这里发送任何 Frame
    ///（真实串行权/设备权限由上层验证）。生产接线在 Task3/5。
    pub fn reserve_with_barrier_takeover(
        &self,
        scope: &ThreadKey,
        source_action_id: &str,
        target_action_id: &str,
        grant_attempt: i64,
        route: ControlRoute,
        resolved_at: i64,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            dao::reserve_with_barrier_takeover_conn(
                c,
                scope,
                source_action_id,
                target_action_id,
                grant_attempt,
                route,
                resolved_at,
            )
            .map_err(db_err)
        })
    }

    /// Task5：多源显式强制插队接管（crate 内缝，不入公共 API）。源集合 **0..N**
    /// （空切片合法 = 无历史限制）。单事务：非空源逐个存在 + thread 归属核对 →
    /// 目标 queued→reserved（一次）→ 对应 attempt 首次授权消费（一次）→ 逐源
    /// explicit 记录（空源 0 条，不伪造）→ reserve 审计（一次）；目标已离开
    /// queued / 授权缺失或已消费 `false`，事务回滚零效果；非法源 `Err`（保留
    /// Task2 原错误语义，不吞成 false）。不改源投递状态/暂停，不从这里发送任何
    /// Frame（真实串行权由上层验证）。
    pub(crate) fn reserve_with_barrier_takeover_sources(
        &self,
        scope: &ThreadKey,
        source_action_ids: &[String],
        target_action_id: &str,
        grant_attempt: i64,
        route: ControlRoute,
        resolved_at: i64,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            dao::reserve_with_barrier_takeover_sources_conn(
                c,
                scope,
                source_action_ids,
                target_action_id,
                grant_attempt,
                route,
                resolved_at,
            )
            .map_err(db_err)
        })
    }

    /// Task7：reserve 的 checked 闸（crate 内）——取得连接锁 + IMMEDIATE 写事务
    /// 资格并完成全部源只读校验后、首条 UPDATE 前，调用 `validate`（最终闸）：
    /// false = 意图已换代/到期 → `StaleIntent`（回滚零业务 mutation；grant 不
    /// 消费、explicit/audit 无增量）。`validate` 内只做 registry 短锁读 + 现场
    /// 单调时刻判定（无 DB/await/回调）。
    pub(crate) fn reserve_with_barrier_takeover_sources_checked(
        &self,
        scope: &ThreadKey,
        source_action_ids: &[String],
        target_action_id: &str,
        grant_attempt: i64,
        route: ControlRoute,
        validate: impl FnOnce() -> bool,
    ) -> Result<dao::CheckedMutation<bool>, StoreError> {
        self.with(|c| {
            dao::reserve_with_barrier_takeover_sources_checked_conn(
                c,
                scope,
                source_action_ids,
                target_action_id,
                grant_attempt,
                route,
                || validate().then(now_ms),
            )
            .map_err(db_err)
        })
    }

    /// 本设备的动作视图（其他设备 / 不存在 → `Ok(None)`；HTTP 层 404 语义）。
    /// H04：同 ID 重放的**账本快照**（设备隔离；用于零预算/幂等判定，不写）。
    /// Task5（Spec 复审 Gap1 返修）：**Result 保留读取**——DB 故障如实上抛
    /// （接管事务 CAS false 后按目标真实状态分派 LeftQueue/仍 queued 的分类，
    /// 不得把读取错误吞成「已离队」假报）。
    pub(crate) fn snapshot_for_device_result(
        &self,
        action_id: &str,
        device_id: &str,
    ) -> Result<Option<ActionSnapshot>, StoreError> {
        self.with(|c| {
            let row = dao::get_row(c, action_id).map_err(db_err)?;
            Ok(row
                .filter(|row| row.device_id == device_id)
                .map(|row| ActionSnapshot {
                    request_key: row.request_key,
                    context_token: row.context_token,
                    kind: row.kind,
                    payload_hash: row.payload_hash,
                    receipt: row.receipt,
                    state: row.state,
                    route: row.route,
                }))
        })
    }

    /// 本设备的动作视图（旧公开 Option 口径，兼容保留）：读取失败按 `None`
    /// （历史语义）。生产分类路径用 [`Self::snapshot_for_device_result`]。
    pub fn snapshot_for_device(&self, action_id: &str, device_id: &str) -> Option<ActionSnapshot> {
        self.snapshot_for_device_result(action_id, device_id)
            .ok()
            .flatten()
    }

    pub fn get_for_device(
        &self,
        action_id: &str,
        device_id: &str,
    ) -> Result<Option<CodexActionView>, StoreError> {
        self.with(|c| {
            let Some(row) = dao::get_row(c, action_id).map_err(db_err)? else {
                return Ok(None);
            };
            if row.device_id != device_id {
                return Ok(None);
            }
            view_of(c, row).map(Some).map_err(db_err)
        })
    }

    /// S4：无设备隔离的动作视图（核对核心的账本读——属主隔离由端点先行完成，
    /// 核对过程需要跨收敛步骤重读同一行）。无行 → None。
    pub fn get_for_device_unisolated(&self, action_id: &str) -> Option<CodexActionView> {
        self.with(|c| {
            let Some(row) = dao::get_row(c, action_id).map_err(db_err)? else {
                return Ok(None);
            };
            view_of(c, row).map(Some).map_err(db_err)
        })
        .ok()
        .flatten()
    }

    /// 启动恢复（构造时已调用；重启测试可显式再调）。
    pub fn recover_reserved(&self) -> Result<usize, StoreError> {
        self.with(|c| dao::recover_reserved_conn(c, now_ms()).map_err(db_err))
    }

    /// 本设备在该 Thread 的 queued 列表（position = 跨设备 FIFO 实际位置，1 起）。
    pub fn list_queued(
        &self,
        key: &ThreadKey,
        device_id: &str,
    ) -> Result<Vec<CodexActionView>, StoreError> {
        self.with(|c| {
            let rows = dao::queued_for_thread_conn(c, &key.thread_id).map_err(db_err)?;
            let mut out = Vec::new();
            for (idx, row) in rows.iter().enumerate() {
                if row.device_id != device_id {
                    continue;
                }
                let view = view_of(c, row.clone()).map_err(db_err)?;
                out.push(CodexActionView {
                    position: Some(idx + 1),
                    ..view
                });
            }
            Ok(out)
        })
    }

    /// 线程级是否存在 queued 普通消息（跨设备）——清“无队列的陈旧暂停”专用；
    /// 不得用本设备 `list_queued` 代替，否则会误清别台设备仍在排队的保护闩。
    pub fn has_queued_for_thread(&self, key: &ThreadKey) -> Result<bool, StoreError> {
        self.with(|c| {
            Ok(!dao::queued_for_thread_conn(c, &key.thread_id)
                .map_err(db_err)?
                .is_empty())
        })
    }

    /// 撤回：CAS queued→cancelled（仅属主设备），保留 actionId 墓碑、清正文并审计。
    /// reserved/accepted/unknown 不可撤（false）。
    pub fn retract(&self, action_id: &str, device_id: &str) -> Result<bool, StoreError> {
        self.with(|c| dao::retract_conn(c, action_id, device_id, now_ms()).map_err(db_err))
    }

    /// 同锁读取正文并撤回；派发 CAS 先赢则绝不返回正文。
    pub fn retract_for_edit(
        &self,
        action_id: &str,
        device_id: &str,
        key: &ThreadKey,
    ) -> Result<Option<String>, StoreError> {
        self.with(|c| {
            let Some(row) = dao::get_row(c, action_id).map_err(db_err)? else {
                return Ok(None);
            };
            if row.device_id != device_id
                || row.thread_id != key.thread_id
                || row.kind != "send"
                || row.state != ActionState::Queued
            {
                return Ok(None);
            }
            let mut text = row.queued_text.unwrap_or_default();
            if row.signature_applied == Some(true)
                && !crate::inject::normalize::is_slash_message(&text)
            {
                let suffix = format!(
                    " [mobile {}]",
                    crate::inject::normalize::normalize_newlines(&row.device_name)
                );
                if let Some(body) = text.strip_suffix(&suffix) {
                    text = body.to_string();
                }
            }
            if !dao::retract_conn(c, action_id, device_id, now_ms()).map_err(db_err)? {
                return Ok(None);
            }
            Ok(Some(text))
        })
    }

    /// 「远程消息带设备签名」设置（缺省关）。登记动作时读一次并冻结，
    /// 之后排队/重启/重试都不再读——保证同一 actionId 的 wire 文本恒定。
    pub fn message_signature_enabled(&self) -> bool {
        self.store
            .with(|c| {
                Ok::<_, StoreError>(crate::inject::normalize::message_signature_enabled_conn(c))
            })
            .unwrap_or(false)
    }

    /// 派发前复核设备在册（吊销即拒发——「每次真正派发前再核设备在册」）。
    pub fn device_valid(&self, device_id: &str) -> bool {
        self.store
            .with(|c| pairing::device_valid(c, device_id, now_ms()))
    }

    // ---- PR #117 兼容 fence ----

    /// 置 fence（compat bridge 在发送前调用：持久 reserved + fence）。
    pub fn set_compat_fence(
        &self,
        action_id: &str,
        message_id: Option<&str>,
        turn_id: Option<&str>,
    ) -> Result<(), StoreError> {
        self.with(|c| {
            dao::set_compat_fence_conn(c, action_id, message_id, turn_id, now_ms()).map_err(db_err)
        })
    }

    /// 登记 fence 只读核对证据（rollout 基线 + 已组装文本 hash；随 fence 持久保存，
    /// 跨热重启与应用重启有效）。
    pub fn set_compat_evidence(
        &self,
        action_id: &str,
        rollout_path: Option<&str>,
        rollout_baseline: Option<u64>,
        wire_hash: Option<&str>,
    ) -> Result<(), StoreError> {
        self.with(|c| {
            dao::set_compat_evidence_conn(
                c,
                action_id,
                rollout_path,
                rollout_baseline,
                wire_hash,
                now_ms(),
            )
            .map_err(db_err)
        })
    }

    /// P2（2026-10-30）：native 保守屏障的核对证据补录——只补 wire 文本 hash
    /// （尚未登记时写入；幂等，不覆盖 compat bridge 的 rollout 证据）。settle
    /// 路径的 native Unknown 屏障只读核对消费该字段。
    pub fn set_native_wire_evidence(
        &self,
        action_id: &str,
        wire_hash: &str,
    ) -> Result<(), StoreError> {
        self.with(|c| {
            dao::set_native_wire_evidence_conn(c, action_id, wire_hash, now_ms()).map_err(db_err)
        })
    }

    /// 该 Thread 是否有在册 fence（fence 在册 = 队列不接力，界面说明需回 Desktop 核对）。
    pub fn has_compat_fence(&self, key: &ThreadKey) -> Result<bool, StoreError> {
        self.with(|c| dao::has_compat_fence_conn(c, &key.thread_id).map_err(db_err))
    }

    /// 在册 fence 摘要（(route, state, 有绑定 turnId) 三元组）——阻塞原因三态派生。
    pub fn outstanding_fence_summary(
        &self,
        key: &ThreadKey,
    ) -> Result<Vec<(String, String, bool)>, StoreError> {
        self.with(|c| dao::outstanding_fence_summary_conn(c, &key.thread_id).map_err(db_err))
    }

    /// 在册**原生**屏障绑定的 turnId（打断端点的 `expectedTurnId` 安全阀来源）。
    /// 无在册原生屏障 → None。
    pub fn outstanding_native_turn_id(
        &self,
        key: &ThreadKey,
    ) -> Result<Option<String>, StoreError> {
        self.with(|c| dao::outstanding_native_turn_id_conn(c, &key.thread_id).map_err(db_err))
    }

    /// 清 fence：仅终态动作允许（queued/reserved → `Conflict`）。Accepted/Unknown 必须
    /// 先经只读核对（[`reconcile_compat_fence`]）拿到对应 Turn 完成证据；helper
    /// 「已消费」回执不算证据。
    pub fn clear_compat_fence(&self, action_id: &str) -> Result<(), StoreError> {
        self.with(|c| {
            match dao::clear_compat_fence_conn(c, action_id, now_ms()).map_err(db_err)? {
                true => Ok(()),
                false => Err(StoreError::Conflict),
            }
        })
    }

    pub(crate) fn clear_unbound_native_send_fence(
        &self,
        key: &ThreadKey,
        fence: &CompatFence,
        observed_state: ActionState,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            dao::clear_unbound_native_send_fence_conn(c, key, fence, observed_state, now_ms())
                .map_err(db_err)
        })
    }

    /// 若指定属主设备名下的动作已人工解除过保守屏障，返回当前视图（零写入、零在线检查）。
    pub fn already_force_released_view(
        &self,
        action_id: &str,
        device_id: &str,
    ) -> Result<Option<CodexActionView>, StoreError> {
        self.with(|c| {
            let Some(row) = dao::get_row(c, action_id).map_err(db_err)? else {
                return Ok(None);
            };
            if row.device_id != device_id
                || row.route == ControlRoute::DesktopUia
                || row.barrier_force_released_at.is_none()
            {
                return Ok(None);
            }
            Ok(Some(view_of(c, row).map_err(db_err)?))
        })
    }

    /// 人工解除保守屏障（仅属主设备；CAS 安全 + 幂等 + 单调，DAO 侧同事务审计）。
    pub fn force_release_barrier(
        &self,
        action_id: &str,
        device_id: &str,
    ) -> Result<BarrierRelease, StoreError> {
        self.force_release_barrier_scoped(
            action_id,
            device_id,
            dao::ForceReleaseScope::Legacy {
                reject_ordinary_nq_accepted_unbound: false,
            },
        )
    }

    pub(crate) fn force_release_barrier_scoped(
        &self,
        action_id: &str,
        device_id: &str,
        scope: dao::ForceReleaseScope,
    ) -> Result<BarrierRelease, StoreError> {
        let permit_gate = self.uia_write_permit_gate();
        let _permit_guard = permit_gate.write().unwrap_or_else(|e| e.into_inner());
        self.with(|c| {
            Self::map_force_release_row(
                c,
                dao::force_release_barrier_checked_conn(
                    c,
                    action_id,
                    device_id,
                    now_ms(),
                    scope,
                    |commit| Ok::<_, rusqlite::Error>(commit()),
                )
                .map_err(db_err)?
                .map_err(db_err)?,
            )
        })
    }

    /// 带提交同步点回调的人工解除保守屏障：先取得写许可锁与 SQLite 锁并完成 CAS UPDATE +
    /// 审计写入，再在 `tx.commit()` 前进入 `commit_gate` 核验最新实时状态。
    #[cfg(all(any(windows, target_os = "macos"), feature = "codex-native-queue-core"))]
    pub(crate) fn force_release_barrier_with_commit_gate_scoped<E, F>(
        &self,
        action_id: &str,
        device_id: &str,
        scope: dao::ForceReleaseScope,
        commit_gate: F,
    ) -> Result<Result<BarrierRelease, E>, StoreError>
    where
        F: FnOnce(
            Box<dyn FnOnce() -> rusqlite::Result<()> + '_>,
        ) -> Result<rusqlite::Result<()>, E>,
    {
        let permit_gate = self.uia_write_permit_gate();
        let _permit_guard = permit_gate.write().unwrap_or_else(|e| e.into_inner());
        self.with(|c| {
            match dao::force_release_barrier_checked_conn(
                c,
                action_id,
                device_id,
                now_ms(),
                scope,
                commit_gate,
            )
            .map_err(db_err)?
            {
                Ok(row) => Ok(Ok(Self::map_force_release_row(c, row)?)),
                Err(gate_err) => Ok(Err(gate_err)),
            }
        })
    }

    fn map_force_release_row(
        c: &rusqlite::Connection,
        row: dao::ForceReleaseRow,
    ) -> Result<BarrierRelease, StoreError> {
        match row {
            dao::ForceReleaseRow::NotFound => Ok(BarrierRelease::NotFound),
            dao::ForceReleaseRow::Released(row) => {
                let thread_id = row.thread_id.clone();
                Ok(BarrierRelease::Released {
                    view: view_of(c, row).map_err(db_err)?,
                    thread_id,
                })
            }
            dao::ForceReleaseRow::AlreadyReleased(row) => {
                let thread_id = row.thread_id.clone();
                Ok(BarrierRelease::AlreadyReleased {
                    view: view_of(c, row).map_err(db_err)?,
                    thread_id,
                })
            }
            dao::ForceReleaseRow::NotEligible(row) => {
                // 屏障在册，或 compat 兜底回合在飞（fence 尚未武装的瞬态窗口也算
                // ——该行即将走自动落账，报 no_barrier 会误导用户与排障）
                let barrier_in_register = row.compat_outstanding
                    || (matches!(row.state, ActionState::Reserved)
                        && row.route == ControlRoute::HeadlessCompat);
                Ok(BarrierRelease::NotEligible {
                    view: view_of(c, row).map_err(db_err)?,
                    barrier_in_register,
                })
            }
        }
    }

    /// 该 Thread 全部在册屏障的 action_id（队列视图 `blockedActionIds`——人工解除
    /// 端点的靶向清单，前端按钮据此逐个解除）。
    pub fn barrier_action_ids(&self, key: &ThreadKey) -> Result<Vec<String>, StoreError> {
        self.with(|c| dao::barrier_action_ids_conn(c, &key.thread_id).map_err(db_err))
    }

    /// D24（2026-11-26 复审裁决）：自动接力未决未知闸——本 Thread 是否有「普通
    /// 发送的 unknown、无回合身份、保守屏障在册且未人工解除」的行。`true` 时
    /// `flush_thread` 必须停在队首之前（不得跳过它派后继）；手动发送/插队与
    /// 其它 Thread 不受影响。详见 [`dao::unresolved_unknown_without_turn_conn`]。
    pub fn has_unresolved_unknown_without_turn(&self, key: &ThreadKey) -> Result<bool, StoreError> {
        self.with(|c| dao::unresolved_unknown_without_turn_conn(c, &key.thread_id).map_err(db_err))
    }

    // ---- S2：打断后队列持久暂停 + 一次性越队授权 ----

    /// 置 Thread 队列暂停（打断受理/不确定时由打断端点调用；幂等，首次信息保留）。
    /// P3：`pause_turn_id` = 本次停止等待的目标回合（expectedTurnId 安全阀）——
    /// settle 路径按其终态证据自动清除停止类暂停行；None = 未绑定（保守保留）。
    pub fn set_queue_pause(
        &self,
        key: &ThreadKey,
        pause_reason: &str,
        pause_token: &str,
        pause_turn_id: Option<&str>,
    ) -> Result<bool, StoreError> {
        self.set_queue_pauses(key, pause_reason, pause_token, pause_turn_id, None)
            .map(|(inserted, _)| inserted)
    }

    /// 同一动作的在册保护可复用，已解除后再申请必须换代，防止旧恢复请求误删。
    fn priority_hold_conn(
        conn: &Connection,
        key: &ThreadKey,
        action_id: &str,
        linked_pause: Option<&str>,
    ) -> Result<PriorityHold, StoreError> {
        let existing = conn
            .query_row(
                "SELECT pause_token FROM codex_queue_pause WHERE thread_id=?1
             AND pause_reason='priority_hold' AND (priority_action_id=?2 OR
             (priority_action_id IS NULL AND pause_token='priority:' || ?2))",
                rusqlite::params![key.thread_id, action_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        if let Some(token) = existing {
            return Ok(PriorityHold {
                token,
                inserted: false,
            });
        }
        let token = crate::services::codex_desktop_ipc::types::new_uuid();
        conn.execute(
            "INSERT INTO codex_queue_pause
             (thread_id, paused_at, pause_reason, pause_token, priority_action_id, linked_pause_token)
             VALUES (?1, ?2, 'priority_hold', ?3, ?4, ?5)",
            rusqlite::params![key.thread_id, now_ms(), token, action_id, linked_pause],
        ).map_err(db_err)?;
        Ok(PriorityHold {
            token,
            inserted: true,
        })
    }

    pub(crate) fn priority_hold(
        &self,
        key: &ThreadKey,
        action_id: &str,
    ) -> Result<PriorityHold, StoreError> {
        let _wake = AutoRelayChangeOnDrop(&self.auto_relay_changes);
        self.with(|c| {
            let tx = c.unchecked_transaction().map_err(db_err)?;
            let hold = Self::priority_hold_conn(&tx, key, action_id, None)?;
            tx.commit().map_err(db_err)?;
            Ok(hold)
        })
    }

    pub(crate) fn set_queue_pauses(
        &self,
        key: &ThreadKey,
        pause_reason: &str,
        pause_token: &str,
        pause_turn_id: Option<&str>,
        priority_action: Option<&str>,
    ) -> Result<(bool, Option<PriorityHold>), StoreError> {
        // Source/live（合同 §6 + B-R2）：stop 准备先 begin Stop 更新（失效先行），
        // 写屏障后在**同一连接**内权威读回两项完整事实（running = 真实 claimed
        // StopAttempt 行；persistent = 仍在册停止类屏障）再提交——不再以
        // `running: None` 冒充，杜绝初装载健康值被写点整条洗成未知。DB 失败
        // 保守 Unknown。
        let _wake = AutoRelayChangeOnDrop(&self.auto_relay_changes);
        let _gate = self.stop_facts_gate();
        let ticket = self.begin_stop_ticket(key);
        let permit_gate = self.uia_write_permit_gate();
        let permit_guard = permit_gate.write().unwrap_or_else(|e| e.into_inner());
        let result = self.with(|c| {
            let tx = c.unchecked_transaction().map_err(db_err)?;
            // 同一连接锁内检查用户已核对的前序，迟到对账不得重新挂起该事实。
            let resumed = match pause_turn_id {
                Some(turn_id) => {
                    Self::relay_outcome_was_resumed_conn(&tx, key, turn_id, pause_reason)?
                }
                None => false,
            };
            let inserted = if resumed {
                false
            } else {
                dao::set_queue_pause_conn(
                    &tx,
                    &key.thread_id,
                    pause_reason,
                    pause_token,
                    pause_turn_id,
                    now_ms(),
                )
                .map_err(db_err)?
            };
            let priority = priority_action
                .map(|action| {
                    Self::priority_hold_conn(&tx, key, action, inserted.then_some(pause_token))
                })
                .transpose()?;
            let running = dao::thread_stop_running_conn(&tx, &key.thread_id).map_err(db_err)?;
            let persistent =
                dao::thread_has_stop_protection_conn(&tx, &key.thread_id).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(((inserted, priority), running, persistent))
        });
        drop(permit_guard);
        finish_stop_write(ticket, result)
    }

    /// P3：该 Thread 的**停止类**暂停行 `(pause_token, pause_turn_id)`（按
    /// paused_at 升序）。settle 路径的自动解除逐行消费；token 为 NULL 的旧行
    /// 保守跳过（无法按 token 定向清除）。
    pub fn stop_pause_rows(&self, key: &ThreadKey) -> Result<Vec<StopPauseRow>, StoreError> {
        self.with(|c| dao::stop_pause_rows_conn(c, &key.thread_id).map_err(db_err))
    }

    /// 终审 R3：撤回本次打断拥有的暂停（token 不匹配/行不存在 → false，不动他人）。
    /// Source/live：先 begin Stop 更新；仅真实解除才提交 persistent=Some(false)。
    pub fn clear_queue_pause_owned(
        &self,
        key: &ThreadKey,
        pause_token: &str,
    ) -> Result<bool, StoreError> {
        // B-R2：清除后同一连接读回两项完整事实——token 不匹配/行不在/仍有其他
        // 屏障时 persistent 按真实余量提交，不把「清除本次」误判为整线程已无
        // 停止操作。
        let _wake = AutoRelayChangeOnDrop(&self.auto_relay_changes);
        let _gate = self.stop_facts_gate();
        let ticket = self.begin_stop_ticket(key);
        let result = self.with(|c| {
            let cleared = dao::clear_queue_pause_owned_conn(c, &key.thread_id, pause_token)
                .map_err(db_err)?;
            let running = dao::thread_stop_running_conn(c, &key.thread_id).map_err(db_err)?;
            let persistent =
                dao::thread_has_stop_protection_conn(c, &key.thread_id).map_err(db_err)?;
            Ok((cleared, running, persistent))
        });
        finish_stop_write(ticket, result)
    }

    pub(crate) fn queue_pause_view(
        &self,
        key: &ThreadKey,
    ) -> Result<Option<(String, bool, Option<String>)>, StoreError> {
        self.with(|c| dao::queue_pause_view_conn(c, &key.thread_id).map_err(db_err))
    }

    /// Accepted 已提交但暂停还在时，对账只回收该动作的自有暂停。
    pub(crate) fn clear_accepted_priority_holds(
        &self,
        key: Option<&ThreadKey>,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            c.execute(
                "DELETE FROM codex_queue_pause AS p WHERE (?1 IS NULL OR p.thread_id=?1)
                 AND p.pause_reason='priority_hold' AND EXISTS(
                     SELECT 1 FROM codex_actions a WHERE a.thread_id=p.thread_id AND a.state='accepted'
                       AND (p.priority_action_id=a.action_id OR
                            (p.priority_action_id IS NULL AND p.pause_token='priority:' || a.action_id))
                 )",
                [key.map(|key| key.thread_id.as_str())],
            ).map(|count| count != 0).map_err(db_err)
        })
    }

    pub(crate) fn queue_pause_owned(
        &self,
        key: &ThreadKey,
        token: &str,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM codex_queue_pause WHERE thread_id=?1 AND pause_token=?2)",
                rusqlite::params![&key.thread_id, token],
                |row| row.get(0),
            ).map_err(db_err)
        })
    }

    /// Unlike legacy pause reasons, an unresolved Stop cannot be bypassed.
    pub(crate) fn windows_stop_held(&self, key: &ThreadKey) -> Result<bool, StoreError> {
        self.with(|c| dao::has_windows_stop_hold_conn(c, &key.thread_id).map_err(db_err))
    }

    /// 读 Thread 暂停状态（None = 未暂停）。
    pub fn queue_pause(&self, key: &ThreadKey) -> Result<Option<QueuePause>, StoreError> {
        self.with(|c| {
            Ok(dao::queue_pause_conn(c, &key.thread_id)
                .map_err(db_err)?
                .map(|(paused_at, pause_reason, pause_token)| QueuePause {
                    paused_at,
                    pause_reason,
                    pause_token,
                }))
        })
    }

    pub(crate) fn subscribe_auto_relay_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.auto_relay_changes.subscribe()
    }

    /// 同一连接内读取暂停与指定前序的恢复事实；读取失败交由调用方保守阻塞。
    pub(crate) fn auto_relay_store_state(
        &self,
        key: &ThreadKey,
        resumed_check: Option<(&str, &str)>,
    ) -> Result<(bool, bool), StoreError> {
        self.with(|c| {
            let paused = dao::queue_pause_conn(c, &key.thread_id)
                .map_err(db_err)?
                .is_some();
            let resumed = match (paused, resumed_check) {
                (false, Some((turn, reason))) => {
                    Self::relay_outcome_was_resumed_conn(c, key, turn, reason)?
                }
                _ => false,
            };
            Ok((paused, resumed))
        })
    }

    /// 暂停事实与一次非阻塞首写共享顺序；数据库连接在执行回调前释放。
    pub(crate) fn with_auto_relay_store_state<R>(
        &self,
        key: &ThreadKey,
        resumed_check: Option<(&str, &str)>,
        f: impl FnOnce((bool, bool)) -> R,
    ) -> Result<R, StoreError> {
        let _gate = self.stop_facts_gate();
        let state = self.auto_relay_store_state(key, resumed_check)?;
        Ok(f(state))
    }

    fn relay_resume_setting_key(key: &ThreadKey) -> String {
        format!(
            "remote.codex.relay_resume.{}:{}:{}",
            key.host_id.len(),
            key.host_id,
            key.thread_id
        )
    }

    pub(crate) fn relay_outcome_was_resumed(
        &self,
        key: &ThreadKey,
        turn_id: &str,
        reason: &str,
    ) -> bool {
        self.with(|c| Self::relay_outcome_was_resumed_conn(c, key, turn_id, reason))
            .unwrap_or(false)
    }

    fn relay_outcome_was_resumed_conn(
        conn: &Connection,
        key: &ThreadKey,
        turn_id: &str,
        reason: &str,
    ) -> Result<bool, StoreError> {
        let value = crate::database::dao::settings::try_get_setting_conn(
            conn,
            &Self::relay_resume_setting_key(key),
        )
        .map_err(db_err)?;
        Ok(value
            .and_then(|value| serde_json::from_str::<(String, String)>(&value).ok())
            .is_some_and(|(saved_turn, saved_reason)| {
                saved_turn == turn_id && saved_reason == reason
            }))
    }

    /// 定向恢复只解除用户核对的暂停及其同事务新建的优先保护。
    /// `pause_token=None` 仅允许无暂停时的幂等重放；仍有暂停时 fail-closed，
    /// 旧客户端不得借缺省身份清除“当前任意暂停”。目标已消失且另有暂停时返回
    /// [`QueuePauseClear::Stale`]，不得误清替代暂停或核销其结果事实。
    /// Source/live：先 begin Stop 更新；所有分支同连接读回两项完整事实。
    pub fn clear_queue_pause(
        &self,
        key: &ThreadKey,
        pause_token: Option<&str>,
    ) -> Result<QueuePauseClear, StoreError> {
        // B-R2：与 clear_queue_pause_owned 同口径——清除后读回两项完整事实。
        let _wake = AutoRelayChangeOnDrop(&self.auto_relay_changes);
        let _gate = self.stop_facts_gate();
        let ticket = self.begin_stop_ticket(key);
        let result = self.with(|c| {
            let tx = c.unchecked_transaction().map_err(db_err)?;
            // 核销与删除共享快照。定向恢复缺令牌时 SQL 不匹配任何行。
            let target = tx.query_row(
                "SELECT pause_turn_id, pause_reason FROM codex_queue_pause
                 WHERE thread_id=?1 AND pause_token=?2",
                rusqlite::params![key.thread_id, pause_token],
                |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?)),
            ).optional().map_err(db_err)?;
            let Some((pause_turn_id, pause_reason)) = target else {
                let has_pause: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM codex_queue_pause WHERE thread_id=?1)",
                        [&key.thread_id],
                        |row| row.get(0),
                    )
                    .map_err(db_err)?;
                let outcome = match (pause_token, has_pause) {
                    (_, false) => QueuePauseClear::NotPaused,
                    (None, true) => QueuePauseClear::IdentityRequired,
                    (Some(_), true) => QueuePauseClear::Stale,
                };
                let running = dao::thread_stop_running_conn(&tx, &key.thread_id).map_err(db_err)?;
                let persistent = dao::thread_has_stop_protection_conn(&tx, &key.thread_id).map_err(db_err)?;
                tx.commit().map_err(db_err)?;
                return Ok((outcome, running, persistent));
            };
            // #239：即使旧客户端提交正确 token，也不能解除 Windows 专属 Stop
            // hold；只能经专属正式证明 + revision CAS 恢复。拒绝时不要核销旧
            // Turn 结果，也不要清除任何 linked priority hold。
            let cleared = if pause_reason == "windows_stop_review" {
                false
            } else {
                dao::clear_queue_pause_owned_conn(
                    &tx, &key.thread_id, pause_token.expect("matched pause has a token"),
                ).map_err(db_err)?
            };
            if cleared {
                tx.execute(
                    "DELETE FROM codex_queue_pause WHERE thread_id=?1 AND pause_reason='priority_hold'
                     AND linked_pause_token=?2",
                    rusqlite::params![key.thread_id, pause_token],
                ).map_err(db_err)?;
                // 核销到这条暂停 Turn 对应动作为止的旧结果：更旧成功不能在该事实
                // 恢复后重新成为接力依据；更大 seq 的动作与更新暂停绝不受影响。
                if let Some(turn_id) = pause_turn_id {
                    if matches!(
                            pause_reason.as_str(),
                            super::router::RELAY_BLOCKED_TURN_FAILED_REASON
                                | super::router::RELAY_BLOCKED_TURN_INTERRUPTED_REASON
                        )
                    {
                        crate::database::dao::settings::try_set_setting_conn(
                            &tx,
                            &Self::relay_resume_setting_key(key),
                            &serde_json::json!([turn_id, pause_reason]).to_string(),
                        )
                        .map_err(db_err)?;
                    }
                    tx.execute(
                        "UPDATE codex_actions SET compat_turn_id=NULL \
                     WHERE thread_id=?1 AND kind='send' AND route='desktop_ipc' \
                       AND compat_outstanding=0 AND seq <= COALESCE((\
                         SELECT MAX(seq) FROM codex_actions \
                         WHERE thread_id=?1 AND compat_turn_id=?2\
                       ), -1)",
                        rusqlite::params![&key.thread_id, turn_id],
                    )
                    .map_err(db_err)?;
                }
            }
            let running = dao::thread_stop_running_conn(&tx, &key.thread_id).map_err(db_err)?;
            let persistent = dao::thread_has_stop_protection_conn(&tx, &key.thread_id).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            let outcome = if cleared {
                QueuePauseClear::Cleared
            } else {
                // 专属 Stop hold 或已变化令牌：拒绝普通恢复，绝不改删他行。
                QueuePauseClear::Stale
            };
            Ok((outcome, running, persistent))
        });
        finish_stop_write(ticket, result)
    }

    /// 建一次性越队授权（绑定具体 action + thread；同 action 重放幂等）。
    pub fn create_bypass_grant(&self, action_id: &str, key: &ThreadKey) -> Result<(), StoreError> {
        self.with(|c| {
            dao::create_bypass_grant_conn(c, action_id, &key.thread_id, now_ms()).map_err(db_err)
        })
    }

    /// CAS 消费授权（写出前恰好一次）。false = 无此授权 / 跨 thread / 重复消费。
    pub fn consume_bypass_grant(
        &self,
        action_id: &str,
        key: &ThreadKey,
    ) -> Result<bool, StoreError> {
        self.with(|c| {
            dao::consume_bypass_grant_conn(c, action_id, &key.thread_id, now_ms()).map_err(db_err)
        })
    }

    /// R06：优先处理授权的「尝试」铸造（幂等 CAS）。无行 → attempt 1；未消费行
    /// → 不动（同一次授权的重放）；已消费行 → 重铸为下一 attempt（代际 +1、清
    /// 消费位）——调用前提是动作仍 queued（明确零投递回队后的下一次用户授权）。
    /// 与 [`Self::create_bypass_grant`]（越队发送路径，消费后不重铸）语义分叉。
    pub fn mint_bypass_grant(&self, action_id: &str, key: &ThreadKey) -> Result<(), StoreError> {
        self.with(|c| {
            dao::mint_bypass_grant_conn(c, action_id, &key.thread_id, now_ms()).map_err(db_err)
        })
    }

    /// Task5：优先处理授权铸造的 attempt 返回变体（crate 内缝）——与
    /// [`Self::mint_bypass_grant`] 同一幂等 CAS 语义（无行 → attempt 1；未消费行
    /// 不动；已消费行 → 代际 +1、清消费位），并在同一事务内**返回真实 attempt**，
    /// 供接管事务绑定消费与 explicit 记录（不猜测、不另查）。旧返回 `()` 的 mint
    /// API 保持不变。
    /// Task7：unchecked 旧入口——生产路径已改走 [`Self::
    /// mint_bypass_grant_attempt_checked`]；本入口保留给单元测试（签名/语义
    /// 不变）。
    #[cfg(test)]
    #[expect(dead_code, reason = "保留单元测试用的 unchecked 入口")]
    pub(crate) fn mint_bypass_grant_attempt(
        &self,
        action_id: &str,
        key: &ThreadKey,
    ) -> Result<i64, StoreError> {
        self.with(|c| {
            dao::mint_bypass_grant_attempt_conn(c, action_id, &key.thread_id, now_ms())
                .map_err(db_err)
        })
    }

    /// Task7：mint 的 checked 闸（crate 内）——连接锁 + IMMEDIATE 写事务资格就绪
    /// 后、首条 grant INSERT/UPDATE 前，调用 `validate`（最终闸）：false = 意图已
    /// 换代/到期 → `StaleIntent`（回滚零 mutation；此前合法 mint 的 grant 可保留
    /// 未消费，不新增/不重铸 attempt）。`validate` 内只做 registry 短锁读 + 现场
    /// 单调时刻判定（无 DB/await/回调）。
    pub(crate) fn mint_bypass_grant_attempt_checked(
        &self,
        action_id: &str,
        key: &ThreadKey,
        previous_attempt: Option<i64>,
        validate: impl FnOnce() -> bool,
    ) -> Result<dao::CheckedMutation<i64>, StoreError> {
        self.with(|c| {
            dao::mint_bypass_grant_attempt_checked_conn(
                c,
                action_id,
                &key.thread_id,
                previous_attempt,
                || validate().then(now_ms),
            )
            .map_err(db_err)
        })
    }

    /// C02：读停止尝试的占有状态（SQLite 持久，与动作行同生命周期、重启不丢）。
    /// 重放进入时先读：`Claimed | Unknown(_)` → 不得再发停止帧（既有 Unknown 语义）。
    pub fn stop_attempt_phase(&self, action_id: &str) -> Result<dao::StopAttemptPhase, StoreError> {
        self.with(|c| dao::stop_attempt_phase_conn(c, action_id).map_err(db_err))
    }

    /// C02：CAS 占有停止尝试（首帧可能写出之前调用）。false = 行不在账/已有活跃
    /// 占有/旧行未知记录——调用方**不得**发起新停止。
    pub fn claim_stop_attempt(&self, action_id: &str) -> Result<bool, StoreError> {
        // B-R2：StopAttempt 写点纳入同一事实生命周期——先按动作行回读线程并取票
        // （失效先行），写后在同一连接读回两项完整事实再提交。行不在账 = 既有
        // Ok(false) 语义（无需失效）。
        let Some(key) = self.action_thread(action_id)? else {
            return Ok(false);
        };
        let _wake = AutoRelayChangeOnDrop(&self.auto_relay_changes);
        let _gate = self.stop_facts_gate();
        let ticket = self.begin_stop_ticket(&key);
        let result = self.with(|c| {
            let claimed = dao::claim_stop_attempt_conn(c, action_id, now_ms()).map_err(db_err)?;
            let running = dao::thread_stop_running_conn(c, &key.thread_id).map_err(db_err)?;
            let persistent =
                dao::thread_has_stop_protection_conn(c, &key.thread_id).map_err(db_err)?;
            Ok((claimed, running, persistent))
        });
        finish_stop_write(ticket, result)
    }

    /// C02：升级占有的结果为未知原因（R05 语义保留：重放按记录返回）。
    pub fn resolve_stop_attempt_unknown(
        &self,
        action_id: &str,
        reason: &str,
    ) -> Result<bool, StoreError> {
        // B-R2：同 claim——写后同连接读回两项完整事实提交。
        let Some(key) = self.action_thread(action_id)? else {
            return Ok(false);
        };
        let _wake = AutoRelayChangeOnDrop(&self.auto_relay_changes);
        let _gate = self.stop_facts_gate();
        let ticket = self.begin_stop_ticket(&key);
        let result = self.with(|c| {
            let resolved = dao::resolve_stop_attempt_unknown_conn(c, action_id, reason, now_ms())
                .map_err(db_err)?;
            let running = dao::thread_stop_running_conn(c, &key.thread_id).map_err(db_err)?;
            let persistent =
                dao::thread_has_stop_protection_conn(c, &key.thread_id).map_err(db_err)?;
            Ok((resolved, running, persistent))
        });
        finish_stop_write(ticket, result)
    }

    /// C02：CAS 释放占有（仅首写前明确零投递出口调用）——之后的同 action 显式
    /// 重试可再次占有并发起停止。
    pub fn release_stop_attempt(&self, action_id: &str) -> Result<bool, StoreError> {
        // B-R2：同 claim——释放后读回：claimed 行清空 → running 恢复 false；
        // 屏障余量独立判读。
        let Some(key) = self.action_thread(action_id)? else {
            return Ok(false);
        };
        let _wake = AutoRelayChangeOnDrop(&self.auto_relay_changes);
        let _gate = self.stop_facts_gate();
        let ticket = self.begin_stop_ticket(&key);
        let result = self.with(|c| {
            let released =
                dao::release_stop_attempt_conn(c, action_id, now_ms()).map_err(db_err)?;
            let running = dao::thread_stop_running_conn(c, &key.thread_id).map_err(db_err)?;
            let persistent =
                dao::thread_has_stop_protection_conn(c, &key.thread_id).map_err(db_err)?;
            Ok((released, running, persistent))
        });
        finish_stop_write(ticket, result)
    }

    /// 读取该 Thread 全部在册 fence（seq 序；reconcile 迭代输入）。
    pub fn compat_fences(&self, key: &ThreadKey) -> Result<Vec<CompatFence>, StoreError> {
        self.with(|c| dao::compat_fences_conn(c, &key.thread_id).map_err(db_err))
    }

    /// Task6-self-fence：单动作在册 fence 标志（**Result 保留**——接管 Lost 后的
    /// 复读分类用；DB 故障如实上抛映射 store_error，不吞成布尔假象）。crate 内部
    /// 使用，不扩公共 API。行不在由 DAO 侧保守返回 true（见
    /// [`dao::compat_outstanding_conn`]）。
    pub(crate) fn compat_outstanding(&self, action_id: &str) -> Result<bool, StoreError> {
        self.with(|c| dao::compat_outstanding_conn(c, action_id).map_err(db_err))
    }

    /// **原子** compat 派发屏障（R9.1）：fence + 只读核对证据在单条 UPDATE 内持久化
    /// ——成功是 compat bridge 调用真实 helper 的前提；失败（DB 拒绝）时零 helper 调用。
    #[allow(clippy::too_many_arguments)]
    pub fn set_compat_dispatch_barrier(
        &self,
        action_id: &str,
        message_id: Option<&str>,
        turn_id: Option<&str>,
        rollout_path: Option<&str>,
        rollout_baseline: Option<u64>,
        wire_hash: Option<&str>,
    ) -> Result<(), StoreError> {
        self.with(|c| {
            dao::set_compat_dispatch_barrier_conn(
                c,
                action_id,
                message_id,
                turn_id,
                rollout_path,
                rollout_baseline,
                wire_hash,
                now_ms(),
            )
            .map_err(db_err)
        })
    }

    /// 有待发工作（queued 普通消息 / 在册屏障）的 thread 全集（hub 启动恢复与周期
    /// 对账的枚举输入，R7.1/R7.2；空集合零开销）。
    /// R9 复审 P2-2：运行期把超龄 reserved 行收敛为 unknown（等待者取消后账本
    /// 不再永久 Reserved；与启动 recover 同语义）。返回值区分**已提交的零写恢复
    /// 事务**与普通 unknown 收敛——同一 Hub 的旧占位只能凭前者解除。
    pub fn mark_stale_reserved_unknown(&self, max_age_ms: i64) -> dao::StaleReservedSweep {
        self.with(|c| {
            dao::mark_stale_reserved_unknown_conn(c, max_age_ms, now_ms())
                .map_err(|e| StoreError::Database(e.to_string()))
        })
        .unwrap_or_default()
    }

    /// 读取动作的账本终态与回执 turnId（converge 用；不走设备隔离）。
    pub fn action_terminal_state(
        &self,
        action_id: &str,
    ) -> Option<(
        crate::services::codex_desktop_ipc::types::ActionState,
        Option<String>,
    )> {
        self.with(|c| {
            let Ok(mut stmt) =
                c.prepare("SELECT state, receipt_json FROM codex_actions WHERE action_id = ?1")
            else {
                return Ok(None);
            };
            let (state, receipt): (String, Option<String>) =
                match stmt.query_row([action_id], |r| Ok((r.get(0)?, r.get(1)?))) {
                    Ok(v) => v,
                    Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
                    Err(_) => return Ok(None),
                };
            let turn_id = receipt.and_then(|json| {
                serde_json::from_str::<serde_json::Value>(&json)
                    .ok()
                    .and_then(|v| v.get("turnId").and_then(|t| t.as_str()).map(str::to_string))
            });
            let state = match state.as_str() {
                "queued" => crate::services::codex_desktop_ipc::types::ActionState::Queued,
                "reserved" => crate::services::codex_desktop_ipc::types::ActionState::Reserved,
                "accepted" => crate::services::codex_desktop_ipc::types::ActionState::Accepted,
                "rejected" => crate::services::codex_desktop_ipc::types::ActionState::Rejected,
                "unknown" => crate::services::codex_desktop_ipc::types::ActionState::Unknown,
                _ => crate::services::codex_desktop_ipc::types::ActionState::Cancelled,
            };
            Ok(Some((state, turn_id)))
        })
        .unwrap_or(None)
    }

    pub fn threads_with_pending_work(&self) -> Result<Vec<ThreadKey>, StoreError> {
        self.with(|c| {
            dao::threads_with_pending_work_conn(c)
                .map_err(db_err)
                .map(|v| v.into_iter().map(|t| local_thread_key(&t)).collect())
        })
    }

    /// 某 thread 是否有待发工作（R7.3 引用计数挤出保护：有待发工作的 thread 永不被
    /// unfollow 挤出）。
    pub fn thread_has_pending_work(&self, key: &ThreadKey) -> Result<bool, StoreError> {
        self.with(|c| dao::thread_has_pending_work_conn(c, &key.thread_id).map_err(db_err))
    }

    /// 终态行保留期（PR #165 复审 Important）：超过此时长的终态行（accepted/rejected/
    /// cancelled 且无屏障在册）在下一轮清理中被墓碑化（重载荷置 NULL、**绝不删行**，
    /// actionId 重放幂等由 payload_hash/状态列保全）。state='unknown' 行持有屏障
    /// 语义，永不清理。
    pub(crate) const TERMINAL_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

    /// 墓碑化单批上限（周期对账每轮一批，快 SQL 不阻塞；超期存量逐轮收敛）。
    const TOMBSTONE_BATCH: i64 = 500;

    /// 墓碑化超期终态行（启动恢复 + 周期对账各触发一轮；语义见
    /// [`dao::tombstone_expired_terminal_conn`]）。维护性质尽力而为：失败只记日志
    /// 返回 0，绝不阻塞调用方。
    pub fn tombstone_expired_terminal(&self) -> usize {
        self.with(|c| {
            dao::tombstone_expired_terminal_conn(
                c,
                Self::TERMINAL_RETENTION_MS,
                now_ms(),
                Self::TOMBSTONE_BATCH,
            )
            .map_err(db_err)
        })
        .unwrap_or_else(|e| {
            log::error!("codex_actions: 终态行墓碑化失败（原样保留，下轮再试）: {e}");
            0
        })
    }

    /// R6.3：全部 Turn 顺序绑定行（`Router::new` 重启重建内存限制的输入）。
    ///
    /// P6（2026-10-31 用户实机）：**跳过永远无法释放的行**——`state='unknown'` 且
    /// `compat_turn_id` 为空。`release_turn_if_complete` 只在绑定 turnId 时才能取得
    /// 终态证据（无 turnId 直接返回 false），因此这类行一旦重建进内存限制就**永久**
    /// 冻结该线程：新普通消息一律排队，连空闲会话也发不出去（实机表现）。它不是
    /// 「保守的进行中限制」而是「已收尾的未知投递」——持久屏障仍然保留（不自动重发、
    /// 待核对/人工解除），只是不再冒充在飞回合。
    ///
    /// accepted 缺 turnId 的情形保持不变（有 `converge_with_ledger` 补绑路径）。
    pub fn turn_bindings(&self) -> Result<Vec<TurnBinding>, StoreError> {
        self.with(|c| {
            dao::turn_binding_rows_conn(c).map_err(db_err).map(|rows| {
                rows.into_iter()
                    .filter(|r| {
                        // 只有「unknown 且无回合身份」是可证明永不可释放的形态
                        !(r.state == ActionState::Unknown && r.compat_turn_id.is_none())
                    })
                    .map(|r| TurnBinding {
                        action_id: r.action_id,
                        key: local_thread_key(&r.thread_id),
                        turn_id: r.compat_turn_id,
                    })
                    .collect()
            })
        })
    }
}

/// 服务端 ThreadKey 只构造 local（计划公共类型约定）。
fn local_thread_key(thread_id: &str) -> ThreadKey {
    ThreadKey {
        host_id: "local".into(),
        thread_id: thread_id.to_string(),
    }
}

/// R6.3 Turn 顺序绑定（重启后路由器内存重建的输入）：A 路已接受且持久绑定了 turn
/// 身份的动作。
#[derive(Debug, Clone)]
pub struct TurnBinding {
    pub action_id: String,
    pub key: ThreadKey,
    pub turn_id: Option<String>,
}

/// 用户恢复一条已核对暂停的原子结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePauseClear {
    /// 指定的暂停事实确已解除。
    Cleared,
    /// 当前没有任何暂停；同目标重复请求保持幂等成功。
    NotPaused,
    /// 旧客户端未携带身份，但仍有暂停；拒绝猜测清除目标。
    IdentityRequired,
    /// 指定暂停已消失且另有暂停；拒绝清除替代事实。
    Stale,
}

pub(crate) struct PriorityHold {
    pub token: String,
    pub inserted: bool,
}

/// S2：Thread 队列暂停状态（`codex_queue_pause` 行；队列视图与打断回执消费）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuePause {
    pub paused_at: i64,
    pub pause_reason: String,
    /// 现有持久主键的一部分；老库 NULL 行没有可定向恢复的身份。
    pub pause_token: Option<String>,
}

fn view_of(c: &Connection, row: dao::ActionRow) -> rusqlite::Result<CodexActionView> {
    let position = if row.state == ActionState::Queued {
        dao::queued_for_thread_conn(c, &row.thread_id)?
            .iter()
            .position(|r| r.action_id == row.action_id)
            .map(|i| i + 1)
    } else {
        None
    };
    // P4：正文预览原样取自账本 queued_text（不剥签名、不改内容），按字符边界截前
    // 120 字符；queued_text 已清（reserved/终态）→ None。
    let text_preview = row.queued_text.as_deref().map(|t| {
        t.chars()
            .take(ACTION_TEXT_PREVIEW_CHARS)
            .collect::<String>()
    });
    Ok(CodexActionView {
        action_id: row.action_id,
        state: row.state,
        position,
        receipt: row.receipt,
        stage: crate::services::codex_desktop_ipc::types::DeliveryStage::of_state(row.state),
        text_preview,
        route: Some(row.route),
    })
}

/// P4：正文预览截断长度（字符数；前端剥签名后自行决定显示长度）。
const ACTION_TEXT_PREVIEW_CHARS: usize = 120;

fn queued_action_of(row: dao::ActionRow) -> Result<QueuedAction, StoreError> {
    let kind = kind_from_str(&row.kind)
        .ok_or_else(|| StoreError::Database(format!("unknown codex_actions.kind: {}", row.kind)))?;
    Ok(QueuedAction {
        seq: row.seq,
        ctx: ActionContext {
            action_id: row.action_id,
            device_id: row.device_id,
            device_name: row.device_name,
            kind,
            key: ThreadKey {
                // 服务端仅构造 local（计划公共类型约定）
                host_id: "local".to_string(),
                thread_id: row.thread_id,
            },
        },
        raw_text: row.queued_text.unwrap_or_default(),
        signature_applied: row.signature_applied,
        client_message_id: row.client_message_id,
        has_compat_barrier: row.compat_outstanding,
    })
}

pub use dao::CompatFence;

// ============================================================
// 兼容 fence 只读核对（reconcile）
// ============================================================

/// rollout 追加尾窗上限（计划 Task 7：最多 2 MiB）
pub(crate) const FENCE_ROLLOUT_TAIL_CAP: u64 = 2 * 1024 * 1024;

/// 队列副本查询缝（生产 = [`production_queue_holds`]；测试注入替身，绝不触碰真实
/// `~/.codex`）
pub type QueueHoldsSeam = dyn Fn(&str, &str) -> Option<QueueEvidence> + Send + Sync;

/// 只读核对 compat fence（计划 Task 7 接口）：复用既有队列副本查询与有界 rollout
/// 解析（最多追加尾窗 2 MiB），按基线之后**唯一**匹配的用户输入 hash 关联 Turn，再核
/// 其完成。返回 `Ok(true)` 才允许 clear fence——仅 idle 投影、helper「已消费」回执、
/// 「队列没找到」都不足以证明执行完成。
///
/// 返回 `Ok(false)` 的情形：证据字段缺失、读失败、多义（同一文本出现两次）、已被
/// 尾窗截断（无法证明唯一性）、投影与 rollout 归属不一致、消息仍在原生队列、无对应
/// Turn 终态。只读核对不修改 Codex 数据文件。
///
/// `projection` 用于归属一致性核对（rollout 文件名 UUID 必须与投影 thread 一致）；
/// idle/stale 投影本身不构成完成证据，也不构成否决（无原生 owner 时由 rollout 的
/// 明确对应 Turn 终态提供完成证据）。
pub async fn reconcile_compat_fence(
    fence: &CompatFence,
    projection: &ThreadProjection,
) -> Result<bool, ProtocolError> {
    reconcile_compat_fence_with(fence, projection, &|thread, msg_id| {
        production_queue_holds(thread, msg_id)
    })
}

/// seam 可注入版本（测试用；语义同 [`reconcile_compat_fence`]）。
pub fn reconcile_compat_fence_with(
    fence: &CompatFence,
    projection: &ThreadProjection,
    queue_holds: &QueueHoldsSeam,
) -> Result<bool, ProtocolError> {
    // 1. 证据字段完整性（fence 未登记 rollout 基线/文本 hash → 无从核对）
    let Some(path) = fence.rollout_path.as_deref() else {
        return Ok(false);
    };
    let Some(baseline) = fence.rollout_baseline else {
        return Ok(false);
    };
    let Some(wire_hash) = fence.wire_hash.as_deref() else {
        return Ok(false);
    };

    // 2. 归属一致：rollout 文件名必须携带与投影一致的 thread UUID（防拿错 Thread 核对）
    match crate::inject::headless::codex::thread_id_of(path) {
        Some(tid) if tid == projection.thread_id => {}
        _ => return Ok(false),
    }

    // 3. 队列副本：我们的消息仍在原生队列 = 未消费
    if let Some(mid) = fence.queued_message_id.as_deref() {
        if matches!(
            queue_holds(&projection.thread_id, mid),
            Some(QueueEvidence::Ours)
        ) {
            return Ok(false);
        }
    }

    // 4. 有界尾窗读取（最多追加 2 MiB；读失败/截断 → false）
    let Some(tail) = read_rollout_tail(path, baseline, FENCE_ROLLOUT_TAIL_CAP) else {
        return Ok(false);
    };
    if tail.truncated {
        // 追加段超窗：唯一性无法证明（不能「没读到」就当没发生）
        return Ok(false);
    }

    // 5. 基线之后唯一匹配的用户输入 hash → 关联 Turn → 核其终态
    let mut match_count = 0usize;
    let mut completed_after_match = false;
    let mut in_match_turn = false;
    for value in &tail.lines {
        if let Some(text) = rollout_user_input(value) {
            if wire_text_hash(&text) == wire_hash {
                match_count += 1;
                if match_count > 1 {
                    // 多义：同一文本出现两次，无法确定对应哪次投递
                    return Ok(false);
                }
                in_match_turn = true;
                completed_after_match = false;
            } else {
                // 别的输入切开了 Turn 窗口：我们的输入所在 Turn 已无法向后关联
                in_match_turn = false;
            }
        } else if in_match_turn && rollout_task_complete(value, fence.turn_id.as_deref()) {
            completed_after_match = true;
        }
    }
    Ok(match_count == 1 && completed_after_match)
}

struct RolloutTail {
    truncated: bool,
    lines: Vec<serde_json::Value>,
}

/// 读 rollout 基线之后的追加段（最多 `cap` 字节）；文件不增长 → 空段。None = 读失败。
/// 末尾不完整行（并发写入的半个 JSONL）丢弃——保守漏判胜过误判完成。
fn read_rollout_tail(path: &str, baseline: u64, cap: u64) -> Option<RolloutTail> {
    use std::io::{Read, Seek, SeekFrom};
    let len = std::fs::metadata(path).ok()?.len();
    if len <= baseline {
        return Some(RolloutTail {
            truncated: false,
            lines: Vec::new(),
        });
    }
    let region = len - baseline;
    let read_len = region.min(cap.max(1));
    let mut f = std::fs::File::open(path).ok()?;
    f.seek(SeekFrom::Start(baseline)).ok()?;
    let mut buf = vec![0u8; read_len as usize];
    let mut filled = 0usize;
    while filled < buf.len() {
        match f.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    let mut text = String::from_utf8_lossy(&buf[..filled]).into_owned();
    // 丢末尾不完整行（无换行结尾 = 可能是并发写入的一半）
    if !text.ends_with('\n') {
        if let Some(pos) = text.rfind('\n') {
            text.truncate(pos + 1);
        } else {
            text.clear();
        }
    }
    let lines = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    Some(RolloutTail {
        truncated: region > read_len,
        lines,
    })
}

/// rollout 用户输入行提取（实测 JSONL 形态，见 monitor::codex_parser 夹具）：
/// `{"type":"response_item","payload":{"type":"message","role":"user",
///   "content":[{"type":"input_text","text":"…"}]}}`
fn rollout_user_input(value: &serde_json::Value) -> Option<String> {
    let payload = value.get("payload")?;
    if value.get("type").and_then(serde_json::Value::as_str) != Some("response_item") {
        return None;
    }
    if payload.get("type").and_then(serde_json::Value::as_str) != Some("message") {
        return None;
    }
    if payload.get("role").and_then(serde_json::Value::as_str) != Some("user") {
        return None;
    }
    let content = payload.get("content")?.as_array()?;
    let mut text = String::new();
    for item in content {
        if item.get("type").and_then(serde_json::Value::as_str) == Some("input_text") {
            text.push_str(item.get("text").and_then(serde_json::Value::as_str)?);
        }
    }
    (!text.is_empty()).then_some(text)
}

/// Turn 终态行：`{"type":"event_msg","payload":{"type":"task_complete","turn_id":"…"}}`。
/// fence 绑定了 turn_id 时事件必须带同 id；事件缺 turn_id 而需要绑定 → 不算完成。
fn rollout_task_complete(value: &serde_json::Value, want_turn: Option<&str>) -> bool {
    let Some(payload) = value.get("payload") else {
        return false;
    };
    if value.get("type").and_then(serde_json::Value::as_str) != Some("event_msg") {
        return false;
    }
    if payload.get("type").and_then(serde_json::Value::as_str) != Some("task_complete") {
        return false;
    }
    let got = payload.get("turn_id").and_then(serde_json::Value::as_str);
    match (want_turn, got) {
        (Some(want), Some(actual)) => actual == want,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREAD: &str = "0f1e2d3c-1111-4222-8333-444455556666";

    #[test]
    fn same_failed_turn_cannot_repause_after_explicit_resume() {
        let store = ActionStore::new(DeviceStore::memory());
        let key = key();
        let reason = super::super::router::RELAY_BLOCKED_TURN_FAILED_REASON;
        assert!(store
            .set_queue_pause(&key, reason, "pause-1", Some("turn-a"))
            .unwrap());
        assert_eq!(
            store.clear_queue_pause(&key, Some("pause-1")).unwrap(),
            QueuePauseClear::Cleared
        );
        assert!(!store
            .set_queue_pause(&key, reason, "late-pause", Some("turn-a"))
            .unwrap());
        assert!(store.queue_pause(&key).unwrap().is_none());
        assert!(store
            .set_queue_pause(&key, reason, "pause-2", Some("turn-b"))
            .unwrap());
    }

    #[test]
    fn resume_clears_only_paired_hold_and_rejects_previous_generation() {
        let store = ActionStore::new(DeviceStore::memory());
        let key = key();
        let (_, hold) = store
            .set_queue_pauses(
                &key,
                "interrupt_pending",
                "stop",
                Some("turn"),
                Some("action"),
            )
            .unwrap();
        let hold = hold.unwrap();
        let independent = store.priority_hold(&key, "other").unwrap();
        assert_eq!(
            store.priority_hold(&key, "action").unwrap().token,
            hold.token
        );
        assert_eq!(
            store.clear_queue_pause(&key, Some("stop")).unwrap(),
            QueuePauseClear::Cleared
        );
        assert!(!store.queue_pause_owned(&key, &hold.token).unwrap());
        assert!(store.queue_pause_owned(&key, &independent.token).unwrap());
        let next = store.priority_hold(&key, "action").unwrap();
        assert_ne!(next.token, hold.token);
        assert_eq!(
            store.clear_queue_pause(&key, Some(&hold.token)).unwrap(),
            QueuePauseClear::Stale
        );
        assert!(store.queue_pause_owned(&key, &next.token).unwrap());
    }

    #[test]
    fn stop239_old_resume_cannot_clear_dedicated_hold_or_linked_priority() {
        let store = ActionStore::new(DeviceStore::memory());
        let key = key();
        store
            .set_queue_pause(&key, "manual", "manual", None)
            .unwrap();
        let (_, hold) = store
            .set_queue_pauses(
                &key,
                "windows_stop_review",
                "windows-stop",
                Some("turn"),
                Some("prioritized"),
            )
            .unwrap();
        let hold = hold.unwrap();
        store.with(|c| {
            c.execute(
                "INSERT INTO codex_actions(action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,created_at,updated_at,compat_outstanding,compat_turn_id)
                 VALUES ('previous','phone','phone',?1,'send','hash','cm','accepted','desktop_ipc',1,2,0,'turn')",
                [&key.thread_id],
            ).map_err(db_err)?;
            Ok(())
        }).unwrap();

        assert!(!store.clear_queue_pause_owned(&key, "windows-stop").unwrap());
        assert_eq!(
            store.clear_queue_pause(&key, None).unwrap(),
            QueuePauseClear::IdentityRequired
        );
        assert_eq!(
            store.clear_queue_pause(&key, Some("windows-stop")).unwrap(),
            QueuePauseClear::Stale
        );
        assert!(store.queue_pause_owned(&key, "windows-stop").unwrap());
        assert!(store.queue_pause_owned(&key, &hold.token).unwrap());
        let old_turn = store
            .with(|c| {
                c.query_row(
                    "SELECT compat_turn_id FROM codex_actions WHERE action_id='previous'",
                    [],
                    |r| r.get::<_, Option<String>>(0),
                )
                .map_err(db_err)
            })
            .unwrap();
        assert_eq!(
            old_turn.as_deref(),
            Some("turn"),
            "拒绝旧恢复不得核销旧结果"
        );

        assert_eq!(
            store.clear_queue_pause(&key, Some("manual")).unwrap(),
            QueuePauseClear::Cleared
        );
        assert_eq!(
            store.queue_pause(&key).unwrap().unwrap().pause_reason,
            "windows_stop_review"
        );
        assert!(
            store.stop_pause_rows(&key).unwrap().is_empty(),
            "专属 hold 不参与自动 settle"
        );
    }

    #[test]
    fn retry_reuses_preexisting_legacy_hold_without_claiming_it_for_a_new_stop() {
        let store = ActionStore::new(DeviceStore::memory());
        let key = key();
        store
            .set_queue_pause(&key, "priority_hold", "priority:action", None)
            .unwrap();
        let (_, hold) = store
            .set_queue_pauses(
                &key,
                "interrupt_pending",
                "stop",
                Some("turn"),
                Some("action"),
            )
            .unwrap();
        let hold = hold.unwrap();
        assert!(!hold.inserted);
        assert_eq!(hold.token, "priority:action");
        store.clear_queue_pause(&key, Some("stop")).unwrap();
        assert!(store.queue_pause_owned(&key, &hold.token).unwrap());
    }

    #[test]
    fn late_reconciliation_preserves_new_priority_hold() {
        let store = ActionStore::new(DeviceStore::memory());
        let key = key();
        let reason = super::super::router::RELAY_BLOCKED_TURN_FAILED_REASON;
        store
            .set_queue_pause(&key, reason, "pause", Some("turn"))
            .unwrap();
        store.clear_queue_pause(&key, Some("pause")).unwrap();
        let (inserted, hold) = store
            .set_queue_pauses(&key, reason, "late", Some("turn"), Some("action"))
            .unwrap();
        assert!(!inserted);
        assert!(store.queue_pause_owned(&key, &hold.unwrap().token).unwrap());
        assert!(!store.queue_pause_owned(&key, "late").unwrap());
    }

    #[test]
    fn async_active_store_residual_effect_target_never_records_idle_success() {
        use crate::services::codex_desktop_ipc::capability::{CodexOperation, ObservedTarget};
        let store = ActionStore::new(DeviceStore::memory());
        let target = ObservedTarget {
            probe_key: "synthetic-probe".into(),
            package_sha256: "synthetic-sha".into(),
        };
        store.with(|c| {
            let columns: i64 = c.query_row("SELECT count(*) FROM pragma_table_info('codex_actions') WHERE name='async_answer_route'", [], |r| r.get(0)).map_err(db_err)?;
            assert_eq!(columns, 1, "缺少持久异步答题路由列");
            Ok(())
        }).unwrap();
        for (id, route) in [("active", "active_steer"), ("idle", "idle_start")] {
            let ctx = ActionContext {
                action_id: id.into(),
                device_id: "d".into(),
                device_name: "n".into(),
                kind: ActionKind::AsyncQuestion,
                key: key(),
            };
            store
                .register(
                    &ctx,
                    ActionKind::AsyncQuestion,
                    None,
                    None,
                    id,
                    Some("answer"),
                )
                .unwrap();
            store
                .with(|c| {
                    c.execute(
                        "UPDATE codex_actions SET async_answer_route=?2 WHERE action_id=?1",
                        rusqlite::params![id, route],
                    )
                    .map_err(db_err)?;
                    Ok(())
                })
                .unwrap();
            assert!(store.bind_effect_target(id, &target));
        }
        assert_eq!(store.settle_confirmed_effect("active"), None);
        assert_eq!(
            store.settle_confirmed_effect("active"),
            None,
            "重复核对不能产生证据"
        );
        store
            .with(|c| {
                let count: i64 = c
                    .query_row("SELECT count(*) FROM codex_operation_success", [], |r| {
                        r.get(0)
                    })
                    .map_err(db_err)?;
                assert_eq!(count, 0, "active 残留目标不得产生任何成功证据");
                Ok(())
            })
            .unwrap();
        assert_eq!(
            store.settle_confirmed_effect("idle"),
            Some(CodexOperation::AsyncAnswerIdle)
        );
        assert_eq!(store.settle_confirmed_effect("idle"), None);
        store
            .with(|c| {
                let count: i64 = c
                    .query_row("SELECT count(*) FROM codex_operation_success", [], |r| {
                        r.get(0)
                    })
                    .map_err(db_err)?;
                assert_eq!(count, 1, "idle 对照必须恰好记一次成功");
                Ok(())
            })
            .unwrap();
    }

    fn key() -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: THREAD.into(),
        }
    }

    /// payload hash：同 payload 同 hash；换 thread / 答案顺序语义 / requestKey 皆变
    #[test]
    fn payload_hash_is_normalized_and_discriminating() {
        let k = key();
        let base = payload_hash(
            ActionKind::Send,
            &k,
            None,
            None,
            &ActionPayload::Text("你好".into()),
        );
        assert_eq!(base.len(), 64);
        // 同输入稳定
        assert_eq!(
            base,
            payload_hash(
                ActionKind::Send,
                &k,
                None,
                None,
                &ActionPayload::Text("你好".into())
            )
        );
        // 不能只 hash 文本：换 thread/kind/token/requestKey/答案都变
        assert_ne!(
            base,
            payload_hash(
                ActionKind::Send,
                &k,
                None,
                Some("tok"),
                &ActionPayload::Text("你好".into())
            )
        );
        assert_ne!(
            base,
            payload_hash(
                ActionKind::UserInput,
                &k,
                None,
                None,
                &ActionPayload::Text("你好".into())
            )
        );
        assert_ne!(
            payload_hash(
                ActionKind::UserInput,
                &k,
                Some("r"),
                None,
                &ActionPayload::Answers(BTreeMap::from([(
                    "q1".into(),
                    vec!["a".into(), "b".into()]
                )]))
            ),
            payload_hash(
                ActionKind::UserInput,
                &k,
                Some("r"),
                None,
                &ActionPayload::Answers(BTreeMap::from([(
                    "q1".into(),
                    vec!["b".into(), "a".into()]
                )]))
            ),
            "有序答案：顺序不同 hash 不同"
        );
        // BTreeMap 键序无关：构造顺序不同、内容相同 → 同 hash
        let m1 = BTreeMap::from([
            ("a".into(), vec!["1".into()]),
            ("b".into(), vec!["2".into()]),
        ]);
        assert_eq!(
            payload_hash(
                ActionKind::UserInput,
                &k,
                None,
                None,
                &ActionPayload::Answers(m1)
            ),
            payload_hash(
                ActionKind::UserInput,
                &k,
                None,
                None,
                &ActionPayload::Answers(BTreeMap::from([
                    ("b".into(), vec!["2".into()]),
                    ("a".into(), vec!["1".into()])
                ]))
            )
        );
        // approve 与 reject 必须可区分（router 用标记文本）
        assert_ne!(
            payload_hash(
                ActionKind::CommandApproval,
                &k,
                Some("n:1"),
                Some("t"),
                &ActionPayload::Text("approve".into())
            ),
            payload_hash(
                ActionKind::CommandApproval,
                &k,
                Some("n:1"),
                Some("t"),
                &ActionPayload::Text("reject".into())
            )
        );
    }

    /// wire hash 纯文本确定性
    #[test]
    fn wire_text_hash_is_plain_sha256() {
        assert_eq!(wire_text_hash("hi"), wire_text_hash("hi"));
        assert_ne!(wire_text_hash("hi"), wire_text_hash("hi "));
        assert_eq!(wire_text_hash("hi").len(), 64);
    }

    /// P4：队列 DTO 正文预览——queued 行带 textPreview（按字符边界截前 120 字符，
    /// 多字节不切坏）；非 queued 行（reserve 后 queued_text 已清）为 None。
    #[test]
    fn action_view_text_preview_truncates_on_char_boundary() {
        let store = ActionStore::new(DeviceStore::memory());
        let ctx = |id: &str| ActionContext {
            action_id: id.into(),
            device_id: "d".into(),
            device_name: "n".into(),
            kind: ActionKind::Send,
            key: key(),
        };
        // 多字节长文：130 个字符（每字符 3 字节 UTF-8）
        let long = "兔".repeat(130);
        store
            .register(
                &ctx("p4-long"),
                ActionKind::Send,
                None,
                None,
                "h",
                Some(&long),
            )
            .unwrap();
        let view = store.get_for_device("p4-long", "d").unwrap().unwrap();
        let preview = view.text_preview.expect("queued 行必须携带 textPreview");
        assert_eq!(preview.chars().count(), 120, "恰好 120 字符");
        assert_eq!(preview, long.chars().take(120).collect::<String>());
        // 短文本原样给前端（不剥签名、不改内容）
        store
            .register(
                &ctx("p4-short"),
                ActionKind::Send,
                None,
                None,
                "h",
                Some("短正文"),
            )
            .unwrap();
        let view = store.get_for_device("p4-short", "d").unwrap().unwrap();
        assert_eq!(view.text_preview.as_deref(), Some("短正文"));
        // reserve 后 queued_text 已清（既有行为）→ None
        store.reserve("p4-short", ControlRoute::DesktopIpc).unwrap();
        let view = store.get_for_device("p4-short", "d").unwrap().unwrap();
        assert_eq!(view.state, ActionState::Reserved);
        assert!(
            view.text_preview.is_none(),
            "非 queued 行 textPreview 为 None"
        );
    }

    /// 旧库升级安全：无 codex_actions 的旧库经 schema::init 幂等补建，既有表数据不丢
    #[test]
    fn schema_init_upgrades_old_db_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        // 模拟旧库：只有老表（inject_queue + write_audit）并带一行数据
        conn.execute_batch(
            "CREATE TABLE inject_queue (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, \
             agent_type TEXT NOT NULL, device_id TEXT NOT NULL, device_name TEXT NOT NULL, content TEXT NOT NULL, \
             enqueued_at INTEGER NOT NULL, sent_at INTEGER, failed_reason TEXT);
             CREATE TABLE write_audit (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, device_id TEXT NOT NULL, \
             device_name TEXT NOT NULL, agent_type TEXT NOT NULL, session_id TEXT NOT NULL, channel TEXT NOT NULL, \
             action TEXT NOT NULL, summary TEXT NOT NULL, result TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO write_audit (ts, device_id, device_name, agent_type, session_id, channel, action, summary, result) \
             VALUES (1, 'd', 'iPhone', 'claude', 's', 'tmux', 'send', 'sum', 'ok')",
            [],
        )
        .unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        // 新表可用 + 旧数据不丢
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM write_audit", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "既有审计数据不丢");
        conn.execute(
            "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, payload_hash, client_message_id, state, created_at, updated_at) \
             VALUES ('a', 'd', 'n', 't', 'send', 'h', 'cm', 'queued', 1, 1)",
            [],
        )
        .unwrap();
        // 幂等：重复 init 不炸
        crate::database::schema::init(&conn).unwrap();
    }

    /// DeviceStore::memory 路径（schema::init → migration::migrate）上 ActionStore 可用
    #[test]
    fn store_on_memory_device_store_works() {
        let store = ActionStore::new(DeviceStore::memory());
        let ctx = ActionContext {
            action_id: "a".into(),
            device_id: "no-device".into(),
            device_name: "n".into(),
            kind: ActionKind::Send,
            key: key(),
        };
        let v = store
            .register(&ctx, ActionKind::Send, None, None, "h", Some("原文"))
            .unwrap();
        assert_eq!(v.state, ActionState::Queued);
        assert_eq!(v.position, Some(1));
        let head = store.next_queued(&key()).unwrap().unwrap();
        assert_eq!(head.raw_text, "原文");
        assert!(!head.client_message_id.is_empty());
    }
    #[test]
    fn edit_cas_preserves_body_and_removes_only_frozen_signature() {
        let store = ActionStore::new(DeviceStore::memory());
        for (id, signature, raw, expected) in [
            (
                "signed",
                Some(true),
                "正文 [mobile 自写] [mobile n]",
                "正文 [mobile 自写]",
            ),
            (
                "unsigned",
                Some(false),
                "正文 [mobile n]",
                "正文 [mobile n]",
            ),
            ("legacy", None, "[mobile n] 正文 [1]", "[mobile n] 正文 [1]"),
            ("slash", Some(true), "/cmd [mobile n]", "/cmd [mobile n]"),
        ] {
            let ctx = ActionContext {
                action_id: id.into(),
                device_id: "d".into(),
                device_name: "n".into(),
                kind: ActionKind::Send,
                key: key(),
            };
            store
                .register_signed(&ctx, ActionKind::Send, None, None, id, Some(raw), signature)
                .unwrap();
            assert!(store
                .retract_for_edit(id, "other", &key())
                .unwrap()
                .is_none());
            assert_eq!(
                store.retract_for_edit(id, "d", &key()).unwrap().as_deref(),
                Some(expected)
            );
            assert!(store.retract_for_edit(id, "d", &key()).unwrap().is_none());
        }
        let ctx = ActionContext {
            action_id: "reserved".into(),
            device_id: "d".into(),
            device_name: "n".into(),
            kind: ActionKind::Send,
            key: key(),
        };
        store
            .register(
                &ctx,
                ActionKind::Send,
                None,
                None,
                "h",
                Some("reserved text"),
            )
            .unwrap();
        assert!(store.reserve("reserved", ControlRoute::DesktopIpc).unwrap());
        assert!(store
            .retract_for_edit("reserved", "d", &key())
            .unwrap()
            .is_none());
    }

    // ============================================================
    // UIA 武装屏障：register_signed 拒绝入队 / advance_uia_phase 配对与暂停闸 /
    // 结案后写权恢复。夹具落真实临时文件库（同 DAO 的 uia_file_db 形态），
    // 全程不碰 ~/.tuvis，也不起真实 UIA 会话。
    // ============================================================

    /// 文件库夹具：schema::init → migration::migrate 与实际启动同序，ActionStore
    /// 包裹落盘连接（Arc<Mutex<Connection>>），便于屏障跨语句核对。
    fn uia_file_store(name: &str) -> (tempfile::TempDir, ActionStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{name}.sqlite"));
        let conn = Connection::open(&path).unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        let store = ActionStore::new(DeviceStore::Owned(std::sync::Arc::new(
            std::sync::Mutex::new(conn),
        )));
        (dir, store)
    }

    /// 武装同 thread 的 desktop_uia reserved 动作（register_reserved 自带屏障 + phase）。
    fn arm_uia(store: &ActionStore, id: &str, device_id: &str) {
        let ctx = ActionContext {
            action_id: id.into(),
            device_id: device_id.into(),
            device_name: "iPhone".into(),
            kind: ActionKind::Send,
            key: key(),
        };
        let view = store
            .register_reserved(
                &ctx,
                ActionKind::Send,
                "hash-armed",
                ControlRoute::DesktopUia,
            )
            .unwrap()
            .expect("UIA 登记必须成功");
        assert_eq!(view.state, ActionState::Reserved);
        let route = store
            .with(|conn| Ok(dao::get_row(conn, id).map_err(db_err)?.map(|row| row.route)))
            .unwrap();
        assert_eq!(route, Some(ControlRoute::DesktopUia));
    }

    fn uia_phase_of(store: &ActionStore, id: &str) -> Option<String> {
        store
            .with(|c| {
                c.query_row(
                    "SELECT phase FROM codex_uia_action_phase WHERE action_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db_err)
            })
            .unwrap()
    }

    fn uia_not_sent_receipt(id: &str) -> ActionReceipt {
        ActionReceipt {
            action_id: id.into(),
            delivery: crate::services::codex_desktop_ipc::types::Delivery::NotSent,
            route: ControlRoute::DesktopUia,
            turn_id: None,
            envelope_id: None,
            reason_code: Some("uia_test_not_sent".into()),
        }
    }

    #[test]
    fn armed_uia_fence_rejects_new_register_signed_as_not_sent_without_enqueue() {
        use crate::services::codex_desktop_ipc::types::Delivery;
        let (_dir, store) = uia_file_store("uia-armed-register");
        arm_uia(&store, "uia-armed", "dev-1");
        assert!(store.has_compat_fence(&key()).unwrap(), "前提：屏障在册");

        let ctx = ActionContext {
            action_id: "new-send".into(),
            device_id: "dev-1".into(),
            device_name: "iPhone".into(),
            kind: ActionKind::Send,
            key: key(),
        };
        let view = store
            .register_signed(
                &ctx,
                ActionKind::Send,
                None,
                None,
                "hash-new",
                Some("被屏障拒绝的正文"),
                Some(true),
            )
            .unwrap();
        assert_eq!(view.state, ActionState::Rejected, "屏障命中不入队");
        assert_eq!(view.position, None);
        assert!(view.text_preview.is_none(), "拒绝行不保留待发正文");
        let receipt = view.receipt.expect("拒绝必须带回执");
        assert_eq!(receipt.delivery, Delivery::NotSent);
        assert_eq!(receipt.route, ControlRoute::None);
        assert_eq!(
            receipt.reason_code.as_deref(),
            Some("uia_action_unresolved")
        );
        assert!(
            store.next_queued(&key()).unwrap().is_none(),
            "队列不得新增可派发项"
        );
        assert!(store.queued_action_by_id("new-send").unwrap().is_none());
        assert_eq!(
            uia_phase_of(&store, "new-send"),
            None,
            "被拒动作不建 UIA 阶段行"
        );
    }

    #[test]
    fn settling_armed_uia_action_restores_register_signed_write_right() {
        let (_dir, store) = uia_file_store("uia-settle-restore");
        arm_uia(&store, "uia-armed", "dev-1");
        assert!(store.has_compat_fence(&key()).unwrap());

        store.finish(&uia_not_sent_receipt("uia-armed")).unwrap();
        assert!(
            !store.has_compat_fence(&key()).unwrap(),
            "NotSent 结案同事务清屏障"
        );

        let ctx = ActionContext {
            action_id: "after-settle".into(),
            device_id: "dev-1".into(),
            device_name: "iPhone".into(),
            kind: ActionKind::Send,
            key: key(),
        };
        let view = store
            .register_signed(
                &ctx,
                ActionKind::Send,
                None,
                None,
                "hash-after",
                Some("结案后正文"),
                Some(true),
            )
            .unwrap();
        assert_eq!(view.state, ActionState::Queued, "结案后恢复写权");
        assert_eq!(view.position, Some(1));
        let head = store.next_queued(&key()).unwrap().unwrap();
        assert_eq!(head.raw_text, "结案后正文");
    }

    #[cfg(windows)]
    #[test]
    fn advance_uia_phase_refuses_revoked_pairing_and_keeps_phase() {
        let (_dir, store) = uia_file_store("uia-phase-revoked");
        arm_uia(&store, "uia-1", "dev-1");
        store
            .with(|c| {
                c.execute(
                    "INSERT INTO remote_devices (id, revoked, last_seen_at) VALUES ('dev-1', 1, ?1)",
                    [now_ms()],
                )
                .map_err(db_err)?;
                Ok(())
            })
            .unwrap();

        assert!(matches!(
            store
                .advance_uia_phase("uia-1", "registered", "navigated")
                .unwrap(),
            UiaPhaseAdvance::Refused("device_revoked")
        ));
        assert_eq!(
            uia_phase_of(&store, "uia-1").as_deref(),
            Some("registered"),
            "拒绝推进不得改写阶段"
        );
        assert!(
            store.has_compat_fence(&key()).unwrap(),
            "拒绝推进不得自动撤屏障"
        );
    }

    #[cfg(windows)]
    #[test]
    fn advance_uia_phase_refuses_while_queue_paused_and_keeps_phase() {
        let (_dir, store) = uia_file_store("uia-phase-paused");
        arm_uia(&store, "uia-1", "dev-1");
        store
            .with(|c| {
                c.execute(
                    "INSERT INTO remote_devices (id, revoked, last_seen_at) VALUES ('dev-1', 0, ?1)",
                    [now_ms()],
                )
                .map_err(db_err)?;
                c.execute(
                    "INSERT INTO codex_queue_pause \
                     (thread_id, paused_at, pause_reason, pause_token) \
                     VALUES (?1, ?2, 'interrupt_pending', 'tok-1')",
                    rusqlite::params![THREAD, now_ms()],
                )
                .map_err(db_err)?;
                Ok(())
            })
            .unwrap();

        assert!(matches!(
            store
                .advance_uia_phase("uia-1", "registered", "navigated")
                .unwrap(),
            UiaPhaseAdvance::Refused("uia_queue_paused")
        ));
        assert_eq!(
            uia_phase_of(&store, "uia-1").as_deref(),
            Some("registered"),
            "暂停期间阶段冻结"
        );
    }

    #[cfg(windows)]
    #[test]
    fn advance_uia_phase_advances_when_paired_and_unpaused() {
        let (_dir, store) = uia_file_store("uia-phase-ok");
        arm_uia(&store, "uia-1", "dev-1");
        store
            .with(|c| {
                c.execute(
                    "INSERT INTO remote_devices (id, revoked, last_seen_at) VALUES ('dev-1', 0, ?1)",
                    [now_ms()],
                )
                .map_err(db_err)?;
                Ok(())
            })
            .unwrap();

        assert!(matches!(
            store
                .advance_uia_phase("uia-1", "registered", "navigated")
                .unwrap(),
            UiaPhaseAdvance::Advanced
        ));
        assert_eq!(uia_phase_of(&store, "uia-1").as_deref(), Some("navigated"));
    }
}
