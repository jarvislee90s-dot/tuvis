//! 原生队列动作持久层（T2-1：账本、写前冻结单事务、结案 CAS、阶段推进与重启恢复）。
//!
//! 本文件与 `remote::codex_native_queue_delivery` 的分工：
//!
//! * 本文件只做**持久事实**：写前冻结（票据消费 + 跨通道屏障 + 写权占有 +
//!   `codex_actions` / `codex_native_queue_actions` 两行同事务）、结案 CAS、
//!   单调阶段推进、读回与启动恢复；
//! * 投递编排、CLI 执行、正式历史只读核对与三入口投影归 T2-2
//!   （`remote::codex_native_queue_delivery`）。
//!
//! 阶段与持久事实的权威形状在
//! [`crate::remote::codex_native_queue_delivery`]（`NativeQueuePhase` /
//! `NativeQueueActionFacts`），本文件不重复定义。
//!
//! 不变量（契约 §2.2–§2.4、§5）：
//!
//! * 写前冻结是**单次 `IMMEDIATE` 事务**：任一复核失败整事务回滚（0 写、0 CLI）；
//! * 越过冻结线性化点后 `might_have_submitted = 1` 永不改回，重启只收敛为
//!   `unknown`，**严禁**重新 spawn；
//! * 结案/推进一律 CAS（`WHERE phase = <旧阶段>`），0 行不得误报成功；
//! * `codex_actions.queued_text` 在本通道恒为 `NULL`（正文只存 `payload_hash`）。
//!
//! 契约：`docs/engineering/specs/2026-12-06-codex-windows-native-queue-contract.md`
//! §2.2–§2.4、§5.2–§5.3。

#![allow(dead_code)] // 形状由 T2-2 的投递编排与投影消费。

use rusqlite::{params, Connection, OptionalExtension};

use crate::database::dao::codex_actions::clear_write_claim_conn;
// 冻结入口只服务 Windows 官方 App 原生队列（票据封印/写权占用均为 Windows
// 专用）；通用账本与恢复（结案/阶段推进/读回/重启收敛）不依赖这些导入。
#[cfg(any(windows, target_os = "macos"))]
use crate::database::dao::codex_actions::{
    claim_write_right_conn, get_row, native_queue_thread_barrier_conn,
    read_native_queue_ticket_conn, seal_native_queue_ticket_if_write_right_intact_expired_in_tx,
    ActionRow, NativeQueueTicketIdentity, NativeQueueTicketSeal,
};
use crate::remote::codex_native_queue_delivery::{NativeQueueActionFacts, NativeQueuePhase};
use crate::services::codex_desktop_ipc::types::{ActionReceipt, ControlRoute, Delivery};
use crate::services::codex_formal_history::FormalWatermark;

/// 重启中断收敛的原因码（契约 §5.3；只读核对入口据此投影 `unknown`）。
pub(crate) const NQ_INTERRUPTED_IN_FLIGHT: &str = "nq_interrupted_in_flight";

// ============================================================
// 写前冻结（单次 IMMEDIATE 事务；契约 §5.2 步骤 [5]）
// ============================================================

/// 写前冻结所需的调用方事实。
///
/// * **正文不进入本结构**：调用方只传精确 `payload_hash`（契约 §1.2 第 5 条）；
/// * **票据明文不进入本结构**：只传域分离摘要 `ticket_digest`；
/// * 时钟、批准与水位均在冻结事务内重新读取。
///
/// 普通 Windows dev 的**事务外水位预检**结论（进入冻结事务前完成）。
///
/// 真 reader 复核（`VerifyWatermarkA{FreezeGate1}`）已在事务外跑完；本结构只承载
/// 事务内受限校验所需的最小事实：结论是否成立、绑定身份与时效。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone)]
pub(crate) struct WatermarkPrecheck<'a> {
    /// 预检是否通过（未通过 ⇒ 事务内直接按 `WatermarkChanged` 回滚）。
    pub passed: bool,
    /// 预检针对的宿主代际（与提交参数逐字比对）。
    pub host_generation: &'a str,
    /// 预检针对的动作线程（与本次冻结目标逐字比对）。
    pub thread_id: &'a str,
    /// 预检完成时刻（单调时钟毫秒）与允许的最大陈旧窗口。
    ///
    /// 用**单调时钟**而不是请求的业务时钟：陈旧度是「这次复核到现在过了多久」，
    /// 与可注入的业务时钟（测试里可能冻结）无关；两者混用会让时效校验在冻结
    /// 时钟下恒真。
    pub checked_at_mono_ms: u64,
    pub max_age_ms: u64,
}

/// 进程内单调时钟毫秒（只用于度量「距上次复核过了多久」）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn monotonic_ms() -> u64 {
    use std::sync::OnceLock;
    static ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();
    ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

#[cfg(any(windows, target_os = "macos"))]
impl WatermarkPrecheck<'_> {
    /// 事务内受限校验：结论成立 + 未超过陈旧窗口（单调时钟，不受业务时钟影响）。
    pub(crate) fn is_still_valid(&self) -> bool {
        if !self.passed {
            return false;
        }
        monotonic_ms().saturating_sub(self.checked_at_mono_ms) <= self.max_age_ms
    }

    /// 绑定身份是否与本请求一致（宿主代际 + 动作线程）。
    pub(crate) fn binds_to(&self, host_generation: &str, thread_id: &str) -> bool {
        self.host_generation == host_generation && self.thread_id == thread_id
    }
}

/// 仅 Windows 官方 App 原生队列投递使用（`deliver_native_queue` 的 Windows 分支）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct NativeQueueFreezeRequest<'a> {
    pub action_id: &'a str,
    pub device_id: &'a str,
    pub device_name: &'a str,
    pub thread_id: &'a str,
    /// 域分离票据摘要（`SHA256("tuvis/native-queue-ticket/v1\0" || token)`）。
    pub ticket_digest: &'a str,
    pub host_id: &'a str,
    /// 用户正文的精确 SHA-256 hex（`queued_text` 恒为 NULL）。
    pub payload_hash: &'a str,
    /// NQ 直发原始正文（无 `[mobile 花名]` 签名）→ 生产固定 `Some(false)`。
    pub signature_applied: Option<bool>,
    /// 内部原始串 `"{package_full_name}:{pid}:{create_time_100ns}"`。
    pub host_generation: &'a str,
    pub package_version: &'a str,
    pub cli_version: &'a str,
    /// 同包 CLI 绝对路径的摘要（不落完整路径）。
    pub cli_path_digest: &'a str,
    /// 批准线程 rollout 路径的摘要（不落完整路径）。
    pub rollout_path_digest: &'a str,
    /// 写前实时探测捕获的完整正式历史水位。
    pub watermark: &'a FormalWatermark,
    pub now_source: &'a dyn Fn() -> i64,
    pub approved: &'a dyn Fn(&Connection) -> bool,
    /// 事务内水位复核（M1 / 专用 dev 原语义：在 `IMMEDIATE` 事务内同步等 reader）。
    ///
    /// **普通 Windows dev 不传本闭包**（见 `watermark_precheck`）：它必须在事务外
    /// 完成真 reader 复核，事务内只校验该结果的绑定与时效，避免持 SQLite 写事务
    /// 跑子进程。
    pub watermark_current: Option<&'a dyn Fn() -> bool>,
    /// 普通 Windows dev：事务**外**已完成的水位预检。
    ///
    /// 事务内只做受限校验：取消是否先赢、预检结论是否仍成立（绑定身份 + 时效）。
    /// 真 reader 复核由调用方在进入事务之前完成，执行前另有门 2。
    /// `None` = 走 `watermark_current`（M1 / 专用 dev 逐字不变）。
    pub watermark_precheck: Option<WatermarkPrecheck<'a>>,
    /// 投递取消仲裁（设计 §2「冻结写入/提交的取消仲裁」）。
    ///
    /// 事务内首次观察取消 ⇒ 整事务回滚（[`NativeQueueFreezeOutcome::Cancelled`]），
    /// 不留「已登记票据但无动作行」或「已 claim 但无票据」的半状态；提交之后
    /// 才观察到的取消由调用方的结算所有权另按 `unknown` 收敛（保留原动作/屏障）。
    pub cancelled: &'a dyn Fn() -> bool,
}

/// 冻结成功后的两行持久事实（一次性返回，调用方无需再查）。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone)]
pub(crate) struct NativeQueueFrozenAction {
    pub row: ActionRow,
    pub facts: NativeQueueActionFacts,
}

/// [`freeze_native_queue_action_conn`] 的结论。
///
/// 除 [`Self::Frozen`] 外，所有分支都不留下任何写入（事务回滚）。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum NativeQueueFreezeOutcome {
    /// 两行已同事务提交，线性化点已越过（此后只允许唯一一次 CLI 与结案）。
    Frozen(NativeQueueFrozenAction),
    /// `action_id` 已存在：调用方按重放（全匹配）或冲突（异载荷/异归属）区分。
    /// 票据此时必然已 `registered`，因此本判定**先于**票据复核。
    Existing(ActionRow),
    /// 设备无效或本机批准已撤（调用方映射 403/零泄露）。
    DeviceRefused,
    /// 票据不存在、归属不符、已消费（`registered`/`expired`）或摘要不符。
    TicketInvalid,
    /// 票据尚未消费但已过期（零写；过期封印属于票据检查入口）。
    TicketExpired,
    /// 票据冻结的宿主代际与实时事实不一致。
    HostGenerationChanged,
    /// 票据冻结的包版本/CLI 版本与实时事实不一致。
    PackageCliUnverified,
    /// 同线程仍有未决跨通道屏障（含 `queued`/`reserved` 行）。
    BarrierPresent,
    /// 写权占有失败（已撤销或并发占优）——早于提交，0 CLI。
    ClaimRefused,
    QueuePaused,
    WatermarkChanged,
    /// 冻结事务提交前观察到投递取消：**整事务回滚**（无票据登记、无动作行、
    /// 无屏障、0 CLI）。调用方不得把本结果伪装成水位失败或可重试成功。
    Cancelled,
}

/// 写前冻结：**单次 `IMMEDIATE` 事务**内完成全部复核与两行登记。
///
/// 顺序（每一失败都整事务回滚，0 写）：
///
/// 1. `action_id` 既有行 → [`NativeQueueFreezeOutcome::Existing`]（重放/冲突交给
///    调用方；必须**先于**票据复核，否则重放会被已 `registered` 的票据误拒）；
/// 2. 设备有效（`remote_devices`）+ 本机批准事实；
/// 3. 票据：归属/摘要/路由（`read_native_queue_ticket_conn`）、`disposition IS
///    NULL`、未过期、`host_generation`/`package_version`/`cli_version` 逐字一致；
/// 4. 同线程跨通道屏障不在场（`native_queue_thread_barrier_conn == false`）；
/// 5. `claim_write_right_conn` 占有首次写出权（已撤销 → 0 行 → 拒绝）；
/// 6. 票据 CAS：`disposition IS NULL → 'registered'`（必须恰 1 行）；
/// 7. `codex_actions(state='reserved', route='desktop_native_queue',
///    compat_outstanding=1, queued_text=NULL)`；
/// 8. `codex_native_queue_actions(phase='about_to_spawn', might_have_submitted=1,
///    watermark_json=...)`。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn freeze_native_queue_action_conn(
    conn: &Connection,
    req: &NativeQueueFreezeRequest<'_>,
) -> rusqlite::Result<NativeQueueFreezeOutcome> {
    use NativeQueueFreezeOutcome::*;

    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;

    // 1. 既有动作优先（重放：票据已 registered，不能再走票据复核）。
    if let Some(existing) = get_row(&tx, req.action_id)? {
        return Ok(Existing(existing));
    }
    // 取消仲裁（设计 §2）：首次写之前先看取消。取消先赢 ⇒ 整事务回滚，
    // 不登记任何持久事实（无票据、无 claim、无动作行、无审计），0 CLI。
    if (req.cancelled)() {
        return Ok(Cancelled);
    }
    let now = (req.now_source)();
    // 2. 在事务中重新读取设备、批准文件和暂停状态。
    if !(req.approved)(&tx) || !crate::remote::pairing::device_valid(&tx, req.device_id, now) {
        return Ok(DeviceRefused);
    }
    if crate::database::dao::codex_actions::queue_pause_conn(&tx, req.thread_id)?.is_some() {
        return Ok(QueuePaused);
    }
    // 3. 票据复核：归属/摘要/路由由读口一次匹配（任一不符 → None，零泄露）。
    let identity = NativeQueueTicketIdentity {
        action_id: req.action_id,
        digest: req.ticket_digest,
        device_id: req.device_id,
        thread_id: req.thread_id,
        host_id: req.host_id,
    };
    let Some(ticket) = read_native_queue_ticket_conn(&tx, &identity)? else {
        return Ok(TicketInvalid);
    };
    match ticket.disposition.as_deref() {
        None => {}
        Some("expired") => return Ok(TicketExpired),
        // `registered`（已消费）或任何未知词：一律不可再次登记。
        Some(_) => return Ok(TicketInvalid),
    }
    // 入口已过期也必须走统一事务内守卫（Task 4 / P1-4）：事务内先核本机批准、
    // 现采时钟与当前设备，再核写权并确认到期。失权/设备失效 → 整事务回滚，
    // 零封印、零 not_sent。
    match seal_native_queue_ticket_if_write_right_intact_expired_in_tx(
        &tx,
        req.action_id,
        req.device_id,
        ticket.expires_at,
        req.approved,
        req.now_source,
    )? {
        NativeQueueTicketSeal::Sealed => {
            tx.commit()?;
            return Ok(TicketExpired);
        }
        NativeQueueTicketSeal::NotExpired => {}
        NativeQueueTicketSeal::ApprovalRevoked | NativeQueueTicketSeal::DeviceInvalid => {
            return Ok(DeviceRefused)
        }
        NativeQueueTicketSeal::WriteRevoked => return Ok(ClaimRefused),
    }
    if ticket.host_generation != req.host_generation {
        return Ok(HostGenerationChanged);
    }
    if ticket.package_version != req.package_version || ticket.cli_version != req.cli_version {
        return Ok(PackageCliUnverified);
    }
    // 4. 同线程跨通道未决屏障（含 queued/reserved）不在场。
    if native_queue_thread_barrier_conn(&tx, req.thread_id)? {
        return Ok(BarrierPresent);
    }
    // 慢读必须先完成，再以新时钟复核设备/本机批准/暂停/写权，最后才决定能否
    // 封印到期票。任何失权都直接回滚（零业务写、零封印、零 CLI）。
    // 两种形态在此分叉，M1 / 专用 dev 逐字不变：
    // * `watermark_precheck == None`：事务内同步跑真 reader（原语义）；
    // * `Some(precheck)`：真 reader 已在事务外跑完，这里只做受限校验——取消先赢、
    //   预检结论的绑定身份与时效仍成立。**不**在事务内启动任何子进程。
    let watermark_current = match req.watermark_precheck.as_ref() {
        None => (req
            .watermark_current
            .expect("M1/专用 dev 冻结必须提供事务内水位复核"))(),
        Some(precheck) => {
            if (req.cancelled)() {
                false
            } else if !precheck.binds_to(req.host_generation, req.thread_id) {
                // 预检结论不是针对本次宿主 / 本线程做的：绑定不符，按未证回滚。
                false
            } else {
                precheck.is_still_valid()
            }
        }
    };
    #[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
    run_test_slow_rollout_hook();
    let now = (req.now_source)();
    if !(req.approved)(&tx) || !crate::remote::pairing::device_valid(&tx, req.device_id, now) {
        // 失权直接回滚：即便票已到期也不封印。
        return Ok(DeviceRefused);
    }
    if crate::database::dao::codex_actions::queue_pause_conn(&tx, req.thread_id)?.is_some() {
        return Ok(QueuePaused);
    }
    if !watermark_current {
        return Ok(WatermarkChanged);
    }
    // 统一事务内守卫：先核本机批准/设备/写权，再按事务内实时时钟确认到期；
    // 失权 → 整事务回滚；仅仍获准且确实到期时严格更新一行；0 行/存储错误上抛
    // Err（handler → 503），绝不伪报 not_sent。
    match seal_native_queue_ticket_if_write_right_intact_expired_in_tx(
        &tx,
        req.action_id,
        req.device_id,
        ticket.expires_at,
        req.approved,
        req.now_source,
    )? {
        NativeQueueTicketSeal::ApprovalRevoked | NativeQueueTicketSeal::DeviceInvalid => {
            return Ok(DeviceRefused)
        }
        NativeQueueTicketSeal::WriteRevoked => return Ok(ClaimRefused),
        NativeQueueTicketSeal::Sealed => {
            tx.commit()?;
            return Ok(TicketExpired);
        }
        NativeQueueTicketSeal::NotExpired => {}
    }
    // 5. 占有首次写出权（已撤销/并发占优 → 0 行，绝不越过线性化点）。
    if !claim_write_right_conn(&tx, req.action_id, now)? {
        return Ok(ClaimRefused);
    }
    // 取消仲裁（提交防线，设计 §2）：首次写之后、正式 CAS 之前再看一次取消。
    // 取消先赢 ⇒ 整事务回滚（含 claim 行），不留下「已 claim 但无票据」的半状态。
    if (req.cancelled)() {
        return Ok(Cancelled);
    }
    // 6. 票据 CAS：只允许 NULL → registered，且必须恰 1 行。
    let registered = tx.execute(
        "UPDATE codex_native_queue_ticket SET disposition='registered' \
         WHERE action_id=?1 AND disposition IS NULL",
        [req.action_id],
    )?;
    if registered != 1 {
        // 事务 Drop 回滚（含上面的 claim 行）：绝不留下半截冻结。
        return Ok(TicketInvalid);
    }
    // 7. `codex_actions`：直接以 `reserved` 落行，绝不经过可被 IPC FIFO/批合并
    //    观察到的 `queued` 中间态；`queued_text` 恒 NULL（正文不进账本）。
    let client_message_id = crate::services::codex_desktop_ipc::types::new_uuid();
    tx.execute(
        "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
         request_key, context_token, payload_hash, client_message_id, state, route, \
         queued_text, signature_applied, created_at, updated_at, compat_outstanding) \
         VALUES (?1, ?2, ?3, ?4, 'send', NULL, NULL, ?5, ?6, 'reserved', \
         'desktop_native_queue', NULL, ?7, ?8, ?8, 1)",
        params![
            req.action_id,
            req.device_id,
            req.device_name,
            req.thread_id,
            req.payload_hash,
            client_message_id,
            req.signature_applied.map(i64::from),
            now,
        ],
    )?;
    // 审计起始行（与其他通道同事务；失败即回滚 → DB 失败零投递）。
    let summary = serde_json::json!({
        "actionId": req.action_id,
    })
    .to_string();
    crate::database::dao::write_audit::record_conn_checked(
        &tx,
        now,
        req.device_id,
        req.device_name,
        "codex",
        "native_queue",
        "desktop_native_queue",
        "codex_send",
        &summary,
        "reserved",
    )?;
    // 8. 原生队列持久事实（与 `codex_actions` 一对一）。
    let facts = NativeQueueActionFacts {
        action_id: req.action_id.to_string(),
        ticket_digest: req.ticket_digest.to_string(),
        host_generation: req.host_generation.to_string(),
        package_version: req.package_version.to_string(),
        cli_version: req.cli_version.to_string(),
        cli_path_digest: req.cli_path_digest.to_string(),
        rollout_path_digest: req.rollout_path_digest.to_string(),
        watermark: req.watermark.clone(),
        phase: NativeQueuePhase::AboutToSpawn,
        might_have_submitted: true,
        cli_queue_id: None,
        cli_exit_code: None,
        observed_user_record_end: None,
        observed_turn_id: None,
        replied_record_end: None,
        reason_code: None,
    };
    insert_native_queue_action_in_tx(&tx, &facts, now)?;
    let row = get_row(&tx, req.action_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    // 取消仲裁（最终提交防线）：提交之前再观察一次取消，取消先赢则整事务
    // 回滚，绝不留下「已登记票据但无动作行/无屏障」的半状态。提交之后才到的
    // 取消由调用方的结算所有权按实际提交结果对待（保留原动作与屏障）。
    if (req.cancelled)() {
        return Ok(Cancelled);
    }
    tx.commit()?;
    Ok(Frozen(NativeQueueFrozenAction { row, facts }))
}

/// 将普通原生队列中的本地 `queued` 条目原子升级为 `reserved` + `about_to_spawn`。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn freeze_claimed_local_native_queue_action_conn(
    conn: &Connection,
    req: &NativeQueueFreezeRequest<'_>,
) -> rusqlite::Result<NativeQueueFreezeOutcome> {
    use NativeQueueFreezeOutcome::*;

    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if (req.cancelled)() {
        return Ok(Cancelled);
    }
    let now = (req.now_source)();
    if !(req.approved)(&tx) || !crate::remote::pairing::device_valid(&tx, req.device_id, now) {
        return Ok(DeviceRefused);
    }
    if crate::database::dao::codex_actions::queue_pause_conn(&tx, req.thread_id)?.is_some() {
        return Ok(QueuePaused);
    }
    if crate::database::dao::codex_actions::native_queue_dispatch_barrier_except_action_conn(
        &tx,
        req.thread_id,
        req.action_id,
    )? {
        return Ok(BarrierPresent);
    }
    let watermark_current = match req.watermark_precheck.as_ref() {
        Some(precheck) => {
            precheck.binds_to(req.host_generation, req.thread_id) && precheck.is_still_valid()
        }
        None => false,
    };
    if !watermark_current {
        return Ok(WatermarkChanged);
    }
    if !claim_write_right_conn(&tx, req.action_id, now)? {
        return Ok(ClaimRefused);
    }
    let updated = tx.execute(
        "UPDATE codex_actions SET state='reserved', queued_text=NULL, payload_hash=?1, \
         compat_outstanding=1, updated_at=?2 \
         WHERE action_id=?3 AND device_id=?4 AND thread_id=?5 \
           AND route='desktop_native_queue' AND state='queued'",
        params![
            req.payload_hash,
            now,
            req.action_id,
            req.device_id,
            req.thread_id,
        ],
    )?;
    if updated != 1 {
        return Ok(Cancelled);
    }
    let summary = serde_json::json!({
        "actionId": req.action_id,
    })
    .to_string();
    crate::database::dao::write_audit::record_conn_checked(
        &tx,
        now,
        req.device_id,
        req.device_name,
        "codex",
        "native_queue",
        "desktop_native_queue",
        "codex_send",
        &summary,
        "reserved",
    )?;
    let facts = NativeQueueActionFacts {
        action_id: req.action_id.to_string(),
        ticket_digest: req.ticket_digest.to_string(),
        host_generation: req.host_generation.to_string(),
        package_version: req.package_version.to_string(),
        cli_version: req.cli_version.to_string(),
        cli_path_digest: req.cli_path_digest.to_string(),
        rollout_path_digest: req.rollout_path_digest.to_string(),
        watermark: req.watermark.clone(),
        phase: NativeQueuePhase::AboutToSpawn,
        might_have_submitted: true,
        cli_queue_id: None,
        cli_exit_code: None,
        observed_user_record_end: None,
        observed_turn_id: None,
        replied_record_end: None,
        reason_code: None,
    };
    insert_native_queue_action_in_tx(&tx, &facts, now)?;
    let row = get_row(&tx, req.action_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    if (req.cancelled)() {
        return Ok(Cancelled);
    }
    tx.commit()?;
    Ok(Frozen(NativeQueueFrozenAction { row, facts }))
}

#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
static TEST_SLOW_ROLLOUT_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn install_test_slow_rollout_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_SLOW_ROLLOUT_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = hook;
}

#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
fn run_test_slow_rollout_hook() {
    let hook = TEST_SLOW_ROLLOUT_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

/// 插入一条 `codex_native_queue_actions` 行（只允许在冻结事务内调用）。
#[cfg(any(windows, target_os = "macos"))]
fn insert_native_queue_action_in_tx(
    tx: &rusqlite::Transaction<'_>,
    facts: &NativeQueueActionFacts,
    now: i64,
) -> rusqlite::Result<()> {
    let watermark_json = serde_json::to_string(&facts.watermark)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    tx.execute(
        "INSERT INTO codex_native_queue_actions (action_id, ticket_digest, host_generation, \
         package_version, cli_version, cli_path_digest, rollout_path_digest, watermark_json, \
         phase, might_have_submitted, cli_queue_id, cli_exit_code, observed_user_record_end, \
         observed_turn_id, replied_record_end, reason_code, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?17)",
        params![
            facts.action_id,
            facts.ticket_digest,
            facts.host_generation,
            facts.package_version,
            facts.cli_version,
            facts.cli_path_digest,
            facts.rollout_path_digest,
            watermark_json,
            facts.phase.as_str(),
            i64::from(facts.might_have_submitted),
            facts.cli_queue_id,
            facts.cli_exit_code,
            facts.observed_user_record_end.map(|v| v as i64),
            facts.observed_turn_id,
            facts.replied_record_end.map(|v| v as i64),
            facts.reason_code,
            now,
        ],
    )?;
    Ok(())
}

// ============================================================
// 结案（CAS `phase = 'about_to_spawn'`；契约 §5.2 步骤 [7]）
// ============================================================

/// 一次结案要写入的事实（契约 §5.2 步骤 [7]）。
///
/// 结案只允许从 `about_to_spawn` CAS 出发；目标阶段由 [`Self::phase`] 决定：
/// * [`NativeQueuePhase::NotSent`] → `state='rejected'`, `compat_outstanding=0`,
///   `might_have_submitted=0`（唯一允许证明「从未提交」的失败形态）；
/// * [`NativeQueuePhase::QueuedWaiting`] → `state='accepted'`, 屏障保持；
/// * [`NativeQueuePhase::Unknown`] → `state='unknown'`, 屏障保持。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeQueueSettleFacts<'a> {
    /// 目标阶段：只能是 `not_sent` / `queued_waiting` / `unknown`。
    pub phase: NativeQueuePhase,
    /// CLI 退出码（OS 未启动或超时可以为 `None`）。
    pub cli_exit_code: Option<i32>,
    /// CLI 回执中的队列 ID（仅 exit 0 且解析有效时非空）。
    pub cli_queue_id: Option<&'a str>,
    /// 拒绝/未知原因码。
    pub reason_code: Option<&'a str>,
}

/// 结案（CAS：仅当 `phase = 'about_to_spawn'`），并按 [`NativeQueueSettleFacts`]
/// 同步 `codex_actions.state` / `compat_outstanding`。
///
/// 返回受影响行数（恰为 1 或 0）：CAS 未命中（阶段已变/行不存在）返回 0，调用方
/// 必须按持久事实重新投影，**不得**把 0 当成功。任一 SQL 失败上抛错误（handler
/// 映射为 `nq_ledger_commit_failed`，磁盘保持 `about_to_spawn` → 后续投影恒
/// `unknown`）。
pub(crate) fn settle_native_queue_conn(
    conn: &Connection,
    action_id: &str,
    settle: &NativeQueueSettleFacts<'_>,
    now: i64,
) -> rusqlite::Result<usize> {
    use NativeQueuePhase::*;
    let (state, delivery) = match settle.phase {
        NotSent => ("rejected", Delivery::NotSent),
        QueuedWaiting => ("accepted", Delivery::Accepted),
        Unknown => ("unknown", Delivery::UnknownDelivery),
        // `about_to_spawn` / `observed_in_thread` / `replied_completed` 不是结案目标。
        AboutToSpawn | ObservedInThread | RepliedCompleted => {
            return Err(rusqlite::Error::InvalidQuery)
        }
    };
    // 合法 `queued_waiting` 必须携带非空队列 ID（缺 ID 属于 unknown，不得冒充受理）。
    if settle.phase == QueuedWaiting
        && settle
            .cli_queue_id
            .filter(|value| !value.is_empty())
            .is_none()
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let queue_id = if settle.phase == NotSent {
        None
    } else {
        settle.cli_queue_id.filter(|value| !value.is_empty())
    };
    let submitted = i64::from(settle.phase != NotSent);

    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let nq_changed = tx.execute(
        "UPDATE codex_native_queue_actions SET phase=?2, might_have_submitted=?3, \
         cli_queue_id=?4, cli_exit_code=?5, reason_code=?6, updated_at=?7 \
         WHERE action_id=?1 AND phase='about_to_spawn'",
        params![
            action_id,
            settle.phase.as_str(),
            submitted,
            queue_id,
            settle.cli_exit_code,
            settle.reason_code,
            now,
        ],
    )?;
    if nq_changed != 1 {
        // 事务 Drop 回滚；0 行不是成功。
        return Ok(0);
    }
    let receipt = ActionReceipt {
        action_id: action_id.to_string(),
        delivery,
        route: ControlRoute::DesktopNativeQueue,
        turn_id: None,
        envelope_id: queue_id.map(str::to_string),
        reason_code: settle.reason_code.map(str::to_string),
    };
    let receipt_json = serde_json::to_string(&receipt)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let action_changed = if settle.phase == NotSent {
        // 明确零投递：同事务清屏障与全部兼容证据列（没有 Turn 可等待）。
        tx.execute(
            "UPDATE codex_actions SET state=?2, receipt_json=?3, updated_at=?4, \
             queued_text=NULL, compat_outstanding=0, compat_message_id=NULL, \
             compat_turn_id=NULL, compat_rollout_path=NULL, compat_rollout_baseline=NULL, \
             compat_wire_hash=NULL \
             WHERE action_id=?1 AND route='desktop_native_queue' AND state='reserved'",
            params![action_id, state, receipt_json, now],
        )?
    } else {
        // 受理/未知：屏障保持（人工解除过的行不回置——单调守卫）。
        tx.execute(
            "UPDATE codex_actions SET state=?2, receipt_json=?3, updated_at=?4, \
             queued_text=NULL, \
             compat_outstanding=CASE WHEN barrier_force_released_at IS NULL THEN 1 \
                                    ELSE compat_outstanding END \
             WHERE action_id=?1 AND route='desktop_native_queue' AND state='reserved'",
            params![action_id, state, receipt_json, now],
        )?
    };
    if action_changed != 1 {
        // 行缺失/已被并发收敛：连同上面的 nq UPDATE 一起回滚。
        return Ok(0);
    }
    // 结案 = 本次尝试已结束：写权 claim 演进（清除，行保留供撤销单调性）。
    clear_write_claim_conn(&tx, action_id)?;
    tx.commit()?;
    Ok(1)
}

// ============================================================
// 单调阶段推进（只读核对升级；契约 §2.3/§2.4）
// ============================================================

/// 只读核对升级时随阶段写入的观测事实（契约 §2.4 升级规则 3–4）。
///
/// `None` 表示本次无新证据（`COALESCE` 保留旧值）；`reason_code` 为 `Some` 时
/// 覆盖写入（`unknown` 的原因码；升级为 observed/replied 时传 `None` 清空）。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NativeQueuePhaseEvidence<'a> {
    /// 追加段中精确匹配用户记录的结束位置（`observed_in_thread` 起非空）。
    pub observed_user_record_end: Option<u64>,
    /// 同回合 `task_started`/`task_complete` 的 turn id（可为空）。
    pub observed_turn_id: Option<&'a str>,
    /// 已读到对应回复时，回合完成记录的结束位置。
    pub replied_record_end: Option<u64>,
    /// 本次推进的原因码（`unknown` 必填；其余通常为 `None`）。
    pub reason_code: Option<&'a str>,
    /// 首次观察时「冻结前缀 + 直至匹配用户记录末尾」的字节 SHA-256 hex。
    ///
    /// 与 `observed_user_record_end` / `observed_turn_id` 在**同一事务**写入附属
    /// 锚表，后续核对只读不覆盖；用于发现观察后的截短/同长改写。仅
    /// `queued_waiting → observed_in_thread` 的首次认领传入。
    pub observed_prefix_digest: Option<&'a str>,
    /// 当次样本的**完成证据**（设计 §3）。
    ///
    /// 结案必须带齐：同一样本唯一 `Started(T)` + `Complete(T)` 的位置与非空
    /// `T`。DAO 在事务内按 `action_id + from_phase` 重读当前行，核当次证据
    /// 存在、`turn_id` 非空、与已有 ID 相同，并核边界顺序
    /// （`watermark.file_len < started_end`、`watermark.file_len < user_end`、
    /// `max(user_end, started_end) < complete_end`）。
    pub completion: Option<NativeQueueCompletionEvidence<'a>>,
    /// 调用者观察到的**预期原锚快照**（设计 §3）。
    ///
    /// DAO 必须用它核对事务内当前行与附属锚表的原用户位置、原回合 ID、原
    /// 前缀摘要；不能用事务内现查行自己充当调用者预期，也不能用本次候选
    /// 摘要覆盖已落锚。`queued_waiting` 出发时三项都应为 `None`。
    pub expected_anchor: NativeQueueExpectedAnchor<'a>,
}

/// 调用者观察的原锚快照（DAO 的 CAS 预期值，不参与写入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct NativeQueueExpectedAnchor<'a> {
    pub observed_user_record_end: Option<u64>,
    pub observed_turn_id: Option<&'a str>,
    pub observed_prefix_digest: Option<&'a str>,
}

/// 当次样本的完成证据（位置 + 回合 ID + 样本计数）。
///
/// 父端负责判定「谁能完成」；DAO 只核证据与当前行/预期锚对位，**不信**
/// 「旧 ID 可填缺」。计数是第二道防线：父端若把残缺样本（多个 Started /
/// 多个 Complete / 零正式回复）交进来，DAO 同样拒绝，不结案、不放闸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeQueueCompletionEvidence<'a> {
    /// `TurnStarted(T)` 的记录结束位置。
    pub started_record_end: u64,
    /// `TurnComplete(T)` 的记录结束位置（**结案位置直接用它**）。
    pub complete_record_end: u64,
    /// 回合 ID（非空；逐字与已绑 ID 相同）。
    pub turn_id: Option<&'a str>,
    /// 当次样本里 `TurnStarted` 事件条数（必须恰为 1）。
    pub started_count: u32,
    /// 当次样本里 `TurnComplete` 事件条数（必须恰为 1）。
    pub complete_count: u32,
    /// 当次样本里合法正式回复条数（必须 ≥ 1；零回复不得结案）。
    pub formal_reply_count: u32,
}

/// 单调推进阶段（CAS：仅当当前 `phase == from_phase` 时写入 `to_phase`）。
///
/// 仅服务只读核对升级路径（`queued_waiting` / `observed_in_thread` 出发）：
/// `about_to_spawn` 的三种出口由 [`settle_native_queue_conn`] 与
/// [`recover_interrupted_native_queue_conn`] 独占，避免两条写路径争同一行。
///
/// 同步规则（契约 §2.3 表）：
/// * `replied_completed` → `codex_actions.state='accepted'`、`compat_outstanding=0`；
/// * `observed_in_thread` → `state='accepted'`、屏障保持；
/// * `unknown` → `state='unknown'`、屏障保持（不自动升级/重发）。
///
/// 返回是否命中并写入；未命中（阶段已变/行不存在/非法转移）返回 `Ok(false)`，
/// 调用方必须按持久事实重新投影而不是覆盖。
pub(crate) fn advance_native_queue_phase_conn(
    conn: &Connection,
    action_id: &str,
    from_phase: NativeQueuePhase,
    to_phase: NativeQueuePhase,
    evidence: &NativeQueuePhaseEvidence<'_>,
    now: i64,
) -> rusqlite::Result<bool> {
    use NativeQueuePhase::*;
    // 只读核对只允许从 queued_waiting / observed_in_thread 出发（§2.4.5），
    // 且禁止 queued_waiting 一步跳到 replied_completed（必须先证原宿主并落 observed）。
    if !matches!(from_phase, QueuedWaiting | ObservedInThread)
        || !from_phase.can_transition_to(to_phase)
        || (from_phase == QueuedWaiting && to_phase == RepliedCompleted)
    {
        return Ok(false);
    }
    if from_phase == QueuedWaiting
        && (evidence.expected_anchor.observed_user_record_end.is_some()
            || evidence.expected_anchor.observed_turn_id.is_some()
            || evidence.expected_anchor.observed_prefix_digest.is_some())
    {
        // 首认领只从空锚出发；调用者若带任意原锚预期即视为陈旧/半切换输入。
        return Ok(false);
    }
    if matches!(to_phase, ObservedInThread | RepliedCompleted)
        && evidence.observed_user_record_end.is_none()
    {
        return Ok(false);
    }
    if from_phase == ObservedInThread
        && to_phase == RepliedCompleted
        && evidence
            .expected_anchor
            .observed_prefix_digest
            .filter(|digest| !digest.is_empty())
            .is_none()
    {
        // 结案必须带有效原字节摘要；Observed 来源的 unknown 则允许按当前原值
        // （含缺失）CAS，只写保守原因码，不改锚、不放屏障。
        return Ok(false);
    }
    if from_phase == QueuedWaiting
        && to_phase == ObservedInThread
        && evidence
            .observed_prefix_digest
            .filter(|digest| !digest.is_empty())
            .is_none()
    {
        // 首次认领必须把唯一候选的原字节摘要与阶段同事务落锚；缺摘要宁可
        // 不推进，绝不留下「已 observed 但无锚」的半截状态。
        return Ok(false);
    }
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    // 当前行只用于**核验**调用者快照，绝不作为调用者的预期值；三处锚必须逐字
    // 对上 `expected_anchor`，陈旧输入/半切换调用一律 CAS 不命中。
    let Some(current) = read_native_queue_action_conn(&tx, action_id)? else {
        return Ok(false);
    };
    if current.phase != from_phase
        || current.observed_user_record_end != evidence.expected_anchor.observed_user_record_end
        || current.observed_turn_id.as_deref() != evidence.expected_anchor.observed_turn_id
        || read_native_queue_observed_prefix_digest_conn(&tx, action_id)?.as_deref()
            != evidence.expected_anchor.observed_prefix_digest
    {
        return Ok(false);
    }
    let nq_changed = if from_phase == ObservedInThread {
        let mut completion_turn_id: Option<&str> = None;
        if to_phase == RepliedCompleted {
            // 当次完成证据必须存在：唯一 `Started(T)` + `Complete(T)` 的位置与
            // 非空 `T`（设计 §3：DAO 不信「旧 ID 可填缺」）。
            let Some(completion) = evidence.completion else {
                return Ok(false);
            };
            // 样本完整性（第二道防线）：恰一条 Started、恰一条 Complete、
            // 至少一条正式回复。父端若交进多始/多末/零回复的残缺证据，
            // DAO 一律拒绝，不结案、不放闸。
            if completion.started_count != 1
                || completion.complete_count != 1
                || completion.formal_reply_count == 0
            {
                return Ok(false);
            }
            match completion.turn_id.filter(|value| !value.is_empty()) {
                Some(value) => completion_turn_id = Some(value),
                None => return Ok(false),
            }
            // 已有 ID 必须与当次证据逐字相等；旧空字符串不是合法证明，既不
            // 参与比对，也不得据其结案放闸。只有当前 ID 为 NULL 时才允许由
            // 当次完成证据原子绑定一次。
            match current.observed_turn_id.as_deref() {
                None => {}
                Some(existing) if !existing.is_empty() && Some(existing) == completion_turn_id => {}
                _ => return Ok(false),
            }
            if current.replied_record_end.is_some() {
                return Ok(false);
            }
            // 边界顺序核验：`watermark.file_len < started_end`、
            // `watermark.file_len < user_end`、`max(user_end, started_end) <
            // complete_end`。原用户位置缺失属于残缺预期锚（已有 observed 行
            // 必有位置），一律拒绝。
            let Some(user_end) = evidence.expected_anchor.observed_user_record_end else {
                return Ok(false);
            };
            let watermark_len = current.watermark.file_len;
            if watermark_len >= completion.started_record_end
                || watermark_len >= user_end
                || completion.started_record_end >= completion.complete_record_end
                || user_end.max(completion.started_record_end) >= completion.complete_record_end
            {
                return Ok(false);
            }
        }
        tx.execute(
            "UPDATE codex_native_queue_actions SET phase=?2, updated_at=?3, \
             observed_user_record_end=CASE WHEN observed_user_record_end IS NULL \
                                          THEN ?4 ELSE observed_user_record_end END, \
             observed_turn_id=CASE WHEN observed_turn_id IS NULL \
                                   THEN ?5 ELSE observed_turn_id END, \
             replied_record_end=CASE WHEN replied_record_end IS NULL \
                                     THEN ?6 ELSE replied_record_end END, \
             reason_code=?7 \
             WHERE action_id=?1 AND phase=?8 \
             AND observed_user_record_end IS ?9 AND observed_turn_id IS ?10 \
             AND replied_record_end IS ?11",
            params![
                action_id,
                to_phase.as_str(),
                now,
                evidence
                    .expected_anchor
                    .observed_user_record_end
                    .map(|v| v as i64),
                if to_phase == RepliedCompleted {
                    completion_turn_id
                } else {
                    evidence.observed_turn_id
                },
                if to_phase == RepliedCompleted {
                    evidence.completion.map(|c| c.complete_record_end as i64)
                } else {
                    evidence.replied_record_end.map(|v| v as i64)
                },
                evidence.reason_code,
                from_phase.as_str(),
                current.observed_user_record_end.map(|v| v as i64),
                current.observed_turn_id.as_deref(),
                current.replied_record_end.map(|v| v as i64),
            ],
        )?
    } else {
        tx.execute(
            "UPDATE codex_native_queue_actions SET phase=?2, updated_at=?3, \
             observed_user_record_end=CASE WHEN observed_user_record_end IS NULL \
                                          THEN ?4 ELSE observed_user_record_end END, \
             observed_turn_id=CASE WHEN observed_turn_id IS NULL \
                                   THEN ?5 ELSE observed_turn_id END, \
             replied_record_end=CASE WHEN replied_record_end IS NULL \
                                     THEN ?6 ELSE replied_record_end END, \
             reason_code=?7 \
             WHERE action_id=?1 AND phase=?8 \
             AND observed_user_record_end IS ?9 AND observed_turn_id IS ?10",
            params![
                action_id,
                to_phase.as_str(),
                now,
                evidence.observed_user_record_end.map(|v| v as i64),
                evidence.observed_turn_id,
                evidence.replied_record_end.map(|v| v as i64),
                evidence.reason_code,
                from_phase.as_str(),
                current.observed_user_record_end.map(|v| v as i64),
                current.observed_turn_id.as_deref(),
            ],
        )?
    };
    if nq_changed != 1 {
        return Ok(false);
    }
    // 首次认领：前缀摘要与阶段/用户记录末尾/回合锚在**同一事务**写入附属锚表。
    // 表惰性创建（无需改主 schema）；后续核对只读本行，`INSERT` 失败整事务回滚，
    // 绝不留下「阶段已 observed 但摘要未落」的半截状态。
    if from_phase == QueuedWaiting && to_phase == ObservedInThread {
        if let Some(digest) = evidence.observed_prefix_digest {
            tx.execute(
                "CREATE TABLE IF NOT EXISTS codex_native_queue_observed_anchor (
                    action_id     TEXT PRIMARY KEY REFERENCES codex_native_queue_actions(action_id) ON DELETE CASCADE,
                    prefix_sha256 TEXT NOT NULL
                 )",
                [],
            )?;
            let inserted = tx.execute(
                "INSERT INTO codex_native_queue_observed_anchor(action_id, prefix_sha256) \
                 VALUES (?1, ?2)",
                params![action_id, digest],
            )?;
            if inserted != 1 {
                return Ok(false);
            }
        }
    }
    let action_changed = match to_phase {
        RepliedCompleted | ObservedInThread => {
            let Some(facts) = read_native_queue_action_conn(&tx, action_id)? else {
                return Ok(false);
            };
            let receipt = ActionReceipt {
                action_id: action_id.to_string(),
                delivery: Delivery::Accepted,
                route: ControlRoute::DesktopNativeQueue,
                turn_id: if to_phase == RepliedCompleted {
                    facts.observed_turn_id
                } else {
                    None
                },
                envelope_id: facts.cli_queue_id,
                reason_code: Some(
                    if to_phase == RepliedCompleted {
                        "nq_replied_completed"
                    } else {
                        "nq_observed_in_thread"
                    }
                    .to_string(),
                ),
            };
            let receipt_json = serde_json::to_string(&receipt)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            tx.execute(
                "UPDATE codex_actions SET state='accepted', receipt_json=?2, updated_at=?3, \
                 compat_outstanding=CASE WHEN ?4 THEN 0 ELSE compat_outstanding END, \
                 compat_message_id=CASE WHEN ?4 THEN NULL ELSE compat_message_id END, \
                 compat_turn_id=CASE WHEN ?4 THEN NULL ELSE compat_turn_id END \
                 WHERE action_id=?1 AND route='desktop_native_queue'",
                params![action_id, receipt_json, now, to_phase == RepliedCompleted],
            )?
        }
        Unknown => {
            let receipt = ActionReceipt {
                action_id: action_id.to_string(),
                delivery: Delivery::UnknownDelivery,
                route: ControlRoute::DesktopNativeQueue,
                turn_id: None,
                envelope_id: None,
                reason_code: evidence.reason_code.map(str::to_string),
            };
            let receipt_json = serde_json::to_string(&receipt)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            tx.execute(
                "UPDATE codex_actions SET state='unknown', receipt_json=?2, updated_at=?3, \
                 compat_outstanding=CASE WHEN barrier_force_released_at IS NULL THEN 1 \
                                        ELSE compat_outstanding END \
                 WHERE action_id=?1 AND route='desktop_native_queue'",
                params![action_id, receipt_json, now],
            )?
        }
        // 上面的 can_transition_to 已排除其余目标。
        AboutToSpawn | NotSent | QueuedWaiting => return Ok(false),
    };
    if action_changed != 1 {
        // nq 行与 codex_actions 行必须成对存在；任一缺失整体回滚。
        return Ok(false);
    }
    tx.commit()?;
    Ok(true)
}

// ============================================================
// 读回与未决动作发现
// ============================================================

/// 按 `action_id` 读回一条原生队列动作持久事实。
///
/// 行不存在 / 阶段串非法 / `watermark_json` 损坏一律 `Ok(None)`（调用方不得
/// 猜阶段）。
pub(crate) fn read_native_queue_action_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<NativeQueueActionFacts>> {
    struct Raw {
        action_id: String,
        ticket_digest: String,
        host_generation: String,
        package_version: String,
        cli_version: String,
        cli_path_digest: String,
        rollout_path_digest: String,
        watermark_json: String,
        phase: String,
        might_have_submitted: bool,
        cli_queue_id: Option<String>,
        cli_exit_code: Option<i32>,
        observed_user_record_end: Option<i64>,
        observed_turn_id: Option<String>,
        replied_record_end: Option<i64>,
        reason_code: Option<String>,
    }
    let raw = conn
        .query_row(
            "SELECT action_id, ticket_digest, host_generation, package_version, cli_version, \
             cli_path_digest, rollout_path_digest, watermark_json, phase, might_have_submitted, \
             cli_queue_id, cli_exit_code, observed_user_record_end, observed_turn_id, \
             replied_record_end, reason_code \
             FROM codex_native_queue_actions WHERE action_id=?1",
            [action_id],
            |row| {
                Ok(Raw {
                    action_id: row.get(0)?,
                    ticket_digest: row.get(1)?,
                    host_generation: row.get(2)?,
                    package_version: row.get(3)?,
                    cli_version: row.get(4)?,
                    cli_path_digest: row.get(5)?,
                    rollout_path_digest: row.get(6)?,
                    watermark_json: row.get(7)?,
                    phase: row.get(8)?,
                    might_have_submitted: row.get(9)?,
                    cli_queue_id: row.get(10)?,
                    cli_exit_code: row.get(11)?,
                    observed_user_record_end: row.get(12)?,
                    observed_turn_id: row.get(13)?,
                    replied_record_end: row.get(14)?,
                    reason_code: row.get(15)?,
                })
            },
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Some(phase) = NativeQueuePhase::parse_str(&raw.phase) else {
        return Ok(None);
    };
    let Ok(watermark) = serde_json::from_str::<FormalWatermark>(&raw.watermark_json) else {
        return Ok(None);
    };
    let record_end = |value: Option<i64>| -> Option<Option<u64>> {
        match value {
            None => Some(None),
            Some(v) => u64::try_from(v).ok().map(Some),
        }
    };
    let (Some(observed_user_record_end), Some(replied_record_end)) = (
        record_end(raw.observed_user_record_end),
        record_end(raw.replied_record_end),
    ) else {
        // 负值等损坏形态：保守按不可读处理，不猜阶段/位置。
        return Ok(None);
    };
    Ok(Some(NativeQueueActionFacts {
        action_id: raw.action_id,
        ticket_digest: raw.ticket_digest,
        host_generation: raw.host_generation,
        package_version: raw.package_version,
        cli_version: raw.cli_version,
        cli_path_digest: raw.cli_path_digest,
        rollout_path_digest: raw.rollout_path_digest,
        watermark,
        phase,
        might_have_submitted: raw.might_have_submitted,
        cli_queue_id: raw.cli_queue_id,
        cli_exit_code: raw.cli_exit_code,
        observed_user_record_end,
        observed_turn_id: raw.observed_turn_id,
        replied_record_end,
        reason_code: raw.reason_code,
    }))
}

/// 读回首次观察时持久化的「冻结前缀 + 匹配用户记录末尾」摘要。
///
/// 表由首次观察事务惰性创建；老库/未观察过的动作返回 `None`（调用方必须保守，
/// 不把缺失摘要当成已证）。本函数只读，且永不覆盖锚。
pub(crate) fn read_native_queue_observed_prefix_digest_conn(
    conn: &Connection,
    action_id: &str,
) -> rusqlite::Result<Option<String>> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master \
         WHERE type='table' AND name='codex_native_queue_observed_anchor')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    conn.query_row(
        "SELECT prefix_sha256 FROM codex_native_queue_observed_anchor WHERE action_id=?1",
        [action_id],
        |row| row.get(0),
    )
    .optional()
}

/// 发现本设备在批准线程上的最新未决原生队列动作（契约 §3.4）。
///
/// 判据：`route='desktop_native_queue' AND device_id=? AND thread_id=? AND
/// compat_outstanding=1 AND barrier_force_released_at IS NULL`，按 `seq` 取最新。
/// 返回动作 ID（调用方按 ID 重新读取完整行/事实）。
pub(crate) fn latest_outstanding_native_queue_conn(
    conn: &Connection,
    device_id: &str,
    thread_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT action_id FROM codex_actions \
         WHERE route='desktop_native_queue' AND device_id=?1 AND thread_id=?2 \
         AND compat_outstanding=1 AND barrier_force_released_at IS NULL \
         ORDER BY seq DESC LIMIT 1",
        params![device_id, thread_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
}

/// 按线程查询最新在途 `queued_waiting` / `observed_in_thread` 原生队列动作（不限设备）。
/// 供后台 `flush_ordinary_local_queue_once` 在遇到未决屏障时触发只读对账，
/// 避免手机端切离/未轮询 GET 时第一条动作永远卡在 `queued_waiting` 阻塞后续本地排队消息。
pub(crate) fn latest_outstanding_native_queue_for_thread_conn(
    conn: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT a.action_id FROM codex_actions a \
         JOIN codex_native_queue_actions n ON n.action_id = a.action_id \
         WHERE a.route='desktop_native_queue' AND a.thread_id=?1 \
         AND a.compat_outstanding=1 AND a.barrier_force_released_at IS NULL \
         AND n.phase IN ('queued_waiting', 'observed_in_thread') \
         ORDER BY a.seq DESC LIMIT 1",
        params![thread_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
}

// ============================================================
// 启动恢复（契约 §5.3）
// ============================================================

/// 启动恢复：把全部遗留 `phase = 'about_to_spawn'` 的行收敛为
/// `phase = 'unknown'`、`reason_code = 'nq_interrupted_in_flight'`、
/// `codex_actions.state = 'unknown'`、`compat_outstanding = 1`。
///
/// **严禁重新 spawn 任何 `might_have_submitted = 1` 的动作**（它们可能已提交）。
/// 返回收敛行数。整个收敛在单次 `IMMEDIATE` 事务内完成。
pub(crate) fn recover_interrupted_native_queue_conn(
    conn: &Connection,
    now: i64,
) -> rusqlite::Result<usize> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let action_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT action_id FROM codex_native_queue_actions \
             WHERE phase='about_to_spawn' ORDER BY rowid ASC",
        )?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut converged = 0usize;
    for action_id in action_ids {
        let nq_changed = tx.execute(
            "UPDATE codex_native_queue_actions SET phase='unknown', reason_code=?2, \
             updated_at=?3 WHERE action_id=?1 AND phase='about_to_spawn'",
            params![action_id, NQ_INTERRUPTED_IN_FLIGHT, now],
        )?;
        if nq_changed != 1 {
            continue;
        }
        let receipt = ActionReceipt {
            action_id: action_id.clone(),
            delivery: Delivery::UnknownDelivery,
            route: ControlRoute::DesktopNativeQueue,
            turn_id: None,
            envelope_id: None,
            reason_code: Some(NQ_INTERRUPTED_IN_FLIGHT.to_string()),
        };
        let receipt_json = serde_json::to_string(&receipt)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        // 屏障保持（人工解除过的行不回置——单调守卫）；状态收敛为 unknown。
        // 若 codex_actions 行已不在 reserved（防御性不一致），仍保留其既有状态。
        tx.execute(
            "UPDATE codex_actions SET state='unknown', receipt_json=?2, updated_at=?3, \
             queued_text=NULL, \
             compat_outstanding=CASE WHEN barrier_force_released_at IS NULL THEN 1 \
                                    ELSE compat_outstanding END \
             WHERE action_id=?1 AND route='desktop_native_queue' AND state='reserved'",
            params![action_id, receipt_json, now],
        )?;
        // 中断尝试已经结束：写权 claim 演进（清除）。
        clear_write_claim_conn(&tx, &action_id)?;
        converged += 1;
    }
    tx.commit()?;
    Ok(converged)
}

// ============================================================
// Task 4 / 复审 P1-4：到期封印统一走事务内写权守卫（RED 测试）
//
// 四入口映射：
//   * GET 核对 / POST 预检 —— 共用 `inspect_or_expire_native_queue_ticket_conn`
//     （GET 在动作行缺失时、POST 在静态准入之后都走同一读口）；
//   * 冻结入口已过期 —— `freeze_native_queue_action_conn` 的早期票据复核；
//   * 慢读期间到期 —— 冻结事务内两次 `now_source` 之间推进时钟（`watermark_current`
//     即生产慢读位置；用可注入时钟而非全局钩子，避免与其它测试的钩子串扰）。
//
// 矩阵：有权真过期（恰写一行 + 重放不写）/ 失权且过期（零业务写、不报过期）/
// 封印失败（存储错误上抛，绝不降级 not_sent）。
// ============================================================

#[cfg(all(test, windows))]
mod p1_4_expiry_seal_guard_tests {
    use super::*;
    use crate::database::dao::codex_actions::{
        inspect_or_expire_native_queue_ticket_conn, mint_native_queue_ticket_conn,
        NativeQueueTicketIdentity, NativeQueueTicketInspection,
    };
    use crate::remote::codex_native_queue::HOST_ID;
    use std::cell::Cell;
    use std::rc::Rc;

    const T0: i64 = 1_700_000_000_000;
    const ACTION: &str = "nq-p14-expiry-action";
    const DEVICE: &str = "nq-p14-device";
    const THREAD: &str = "01a17628-1111-7def-8123-0000000000a4";
    const DIGEST: &str = "6a09e667f3bcc909bb2fd4c1e0e6b7f5d1f2e3a4b5c6d7e8f9a0b1c2d3e4f5a6";
    const HOST_GENERATION: &str =
        "OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0:4242:638000000000000000";
    const PACKAGE_VERSION: &str = "0.174.0-alpha.17";
    const CLI_VERSION: &str = "0.174.0-alpha.17";
    /// 慢读窗口内推进时钟的步长（与既有投递测试同值）。
    const SLOW_READ_ADVANCE_MS: i64 = 120_001;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn
    }

    fn identity() -> NativeQueueTicketIdentity<'static> {
        NativeQueueTicketIdentity {
            action_id: ACTION,
            digest: DIGEST,
            device_id: DEVICE,
            thread_id: THREAD,
            host_id: HOST_ID,
        }
    }

    fn seed_device(conn: &Connection, now: i64, revoked: i64) {
        conn.execute(
            "INSERT INTO remote_devices (id, name, last_seen_at, revoked) \
             VALUES (?1, 'iPhone', ?2, ?3)",
            params![DEVICE, now, revoked],
        )
        .unwrap();
    }

    fn seed_ticket(conn: &Connection, expires_at: i64) {
        mint_native_queue_ticket_conn(
            conn,
            &identity(),
            HOST_GENERATION,
            PACKAGE_VERSION,
            CLI_VERSION,
            expires_at,
        )
        .unwrap();
    }

    fn seed_write_revoke(conn: &Connection, revoked_at: i64) {
        conn.execute(
            "INSERT INTO codex_write_revoke (action_id, revoked_at, reason) \
             VALUES (?1, ?2, 'p1-4 test revoke')",
            params![ACTION, revoked_at],
        )
        .unwrap();
    }

    fn disposition(conn: &Connection) -> Option<String> {
        conn.query_row(
            "SELECT disposition FROM codex_native_queue_ticket WHERE action_id=?1",
            [ACTION],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn expired_ticket_rows(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT count(*) FROM codex_native_queue_ticket \
             WHERE action_id=?1 AND disposition='expired'",
            [ACTION],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn assert_zero_business_writes(conn: &Connection) {
        assert_eq!(
            count(conn, "SELECT count(*) FROM codex_actions"),
            0,
            "失权/封印失败不得登记业务动作"
        );
        assert_eq!(
            count(conn, "SELECT count(*) FROM codex_native_queue_actions"),
            0,
            "失权/封印失败不得登记原生队列持久事实"
        );
        assert_eq!(
            count(conn, "SELECT count(*) FROM write_audit"),
            0,
            "失权/封印失败不得写审计"
        );
    }

    /// 任何再次 `UPDATE disposition` 都会失败——用于证明「重放不再写」。
    fn block_ticket_seal(conn: &Connection) {
        conn.execute(
            "CREATE TRIGGER nq_p14_block_seal \
             BEFORE UPDATE OF disposition ON codex_native_queue_ticket \
             BEGIN SELECT RAISE(FAIL, 'nq_p14 seal blocked'); END",
            [],
        )
        .unwrap();
    }

    fn inspect(conn: &Connection, now: i64) -> rusqlite::Result<NativeQueueTicketInspection> {
        // 机械签名适配（B3）：批准闭包在测试内恒 true（设备有效性由 seeded
        // `remote_devices` 行决定），时钟由调用方固定传入。
        let approved = |_: &Connection| true;
        let now_source = move || now;
        inspect_or_expire_native_queue_ticket_conn(conn, &identity(), &approved, &now_source)
    }

    fn watermark() -> FormalWatermark {
        FormalWatermark {
            file_identity: (7, 11),
            file_created: 13,
            session_meta_id: THREAD.to_string(),
            file_len: 0,
            record_count: 0,
            prefix_sha256: [0u8; 32],
        }
    }

    /// 以可注入时钟执行一次写前冻结；`advance_to` 表示慢读窗口内时钟推进到该值
    /// （生产慢读即 `watermark_current` 闭包所在位置）。
    fn freeze_at(
        conn: &Connection,
        clock: &Rc<Cell<i64>>,
        advance_to: Option<i64>,
    ) -> rusqlite::Result<NativeQueueFreezeOutcome> {
        let now_source = {
            let clock = Rc::clone(clock);
            move || clock.get()
        };
        let approved = |_: &Connection| true;
        let watermark_current = {
            let clock = Rc::clone(clock);
            move || {
                if let Some(next) = advance_to {
                    clock.set(next);
                }
                true
            }
        };
        let watermark = watermark();
        let request = NativeQueueFreezeRequest {
            action_id: ACTION,
            device_id: DEVICE,
            device_name: "iPhone",
            thread_id: THREAD,
            ticket_digest: DIGEST,
            host_id: HOST_ID,
            payload_hash: "p1-4-payload-hash",
            signature_applied: Some(false),
            host_generation: HOST_GENERATION,
            package_version: PACKAGE_VERSION,
            cli_version: CLI_VERSION,
            cli_path_digest: "p1-4-cli-path-digest",
            rollout_path_digest: "p1-4-rollout-path-digest",
            watermark: &watermark,
            now_source: &now_source,
            approved: &approved,
            watermark_current: Some(&watermark_current),
            watermark_precheck: None,
            cancelled: &|| false,
        };
        freeze_native_queue_action_conn(conn, &request)
    }

    fn clock_at(now: i64) -> Rc<Cell<i64>> {
        Rc::new(Cell::new(now))
    }

    // --------------------------------------------------------
    // 入口 1/2：GET 核对 + POST 预检（共用 `inspect_or_expire...`）
    // --------------------------------------------------------

    /// 有权且真过期：首次入口单事务恰封印一行；重放（另一入口）幂等返回
    /// 已过期、不再写。GET 与 POST 由此得到一致的 not_sent 结论。
    #[test]
    fn nq_p14_get_post_precheck_expired_write_intact_seals_one_and_replay_idempotent() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 - 1);
        assert_eq!(disposition(&conn), None);

        let first = inspect(&conn, T0).unwrap();
        assert_eq!(
            first,
            NativeQueueTicketInspection::ExpiredNow,
            "有权且真过期：首次入口必须封印"
        );
        assert_eq!(disposition(&conn).as_deref(), Some("expired"));
        assert_eq!(expired_ticket_rows(&conn), 1, "恰封印一行");

        // 重放：UPDATE 被触发器拦截——若再写必 Err，只允许幂等读回。
        block_ticket_seal(&conn);
        let replay = inspect(&conn, T0 + 1).unwrap();
        assert_eq!(
            replay,
            NativeQueueTicketInspection::AlreadyExpired,
            "重放必须返回既有封印结论，GET/POST 回执一致"
        );
        assert_eq!(disposition(&conn).as_deref(), Some("expired"));
        assert_zero_business_writes(&conn);
    }

    /// 失权（写权已撤销）+ 真过期：统一守卫必须先核写权，零写、不得报过期/not_sent。
    #[test]
    fn nq_p14_get_post_precheck_expired_write_revoked_zero_write_and_no_not_sent() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 - 1);
        seed_write_revoke(&conn, T0 - 10);

        let result = inspect(&conn, T0).unwrap();
        assert_eq!(
            disposition(&conn),
            None,
            "写权撤销后不得把 NULL 封印为 expired（零业务写）"
        );
        assert!(
            !matches!(
                result,
                NativeQueueTicketInspection::ExpiredNow
                    | NativeQueueTicketInspection::AlreadyExpired
            ),
            "失权不得报过期/not_sent：{result:?}"
        );
        assert_eq!(expired_ticket_rows(&conn), 0);
        assert_zero_business_writes(&conn);
    }

    /// 当前设备失效（已撤销）+ 真过期：同样不得封印、不得报过期/not_sent。
    #[test]
    fn nq_p14_get_post_precheck_expired_device_invalid_zero_write_and_no_not_sent() {
        let conn = mem();
        seed_device(&conn, T0, 1); // 当前设备已撤销
        seed_ticket(&conn, T0 - 1);

        let result = inspect(&conn, T0).unwrap();
        assert_eq!(disposition(&conn), None, "设备失效后不得封印票据");
        assert!(
            !matches!(
                result,
                NativeQueueTicketInspection::ExpiredNow
                    | NativeQueueTicketInspection::AlreadyExpired
            ),
            "设备失效不得报过期/not_sent：{result:?}"
        );
        assert_zero_business_writes(&conn);
    }

    /// 封印失败：存储错误必须上抛，绝不伪报未发送；事务回滚不留 expired。
    #[test]
    fn nq_p14_get_post_precheck_seal_failure_returns_error_not_not_sent() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 - 1);
        block_ticket_seal(&conn);

        let result = inspect(&conn, T0);
        assert!(result.is_err(), "封印失败必须上抛存储错误：{result:?}");
        assert_eq!(disposition(&conn), None, "失败事务必须回滚");
        assert_zero_business_writes(&conn);
    }

    /// 已封印票 + 写权撤销：读回按归属继续（幂等 AlreadyExpired），
    /// 不得重新封印（触发器证明零 UPDATE 尝试）。
    #[test]
    fn nq_p14_already_sealed_ticket_with_revoked_write_right_stays_readable() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 - 1);
        conn.execute(
            "UPDATE codex_native_queue_ticket SET disposition='expired' WHERE action_id=?1",
            [ACTION],
        )
        .unwrap();
        seed_write_revoke(&conn, T0 - 10);
        block_ticket_seal(&conn);

        let result = inspect(&conn, T0 + 1).unwrap();
        assert_eq!(
            result,
            NativeQueueTicketInspection::AlreadyExpired,
            "已封印票必须继续按归属读回"
        );
        assert_eq!(disposition(&conn).as_deref(), Some("expired"));
        assert_zero_business_writes(&conn);
    }

    // --------------------------------------------------------
    // 入口 3：冻结入口已过期
    // --------------------------------------------------------

    /// 冻结入口已过期 + 有权：单事务恰封印一行，重放不再写且不建业务行。
    #[test]
    fn nq_p14_freeze_entry_expired_write_intact_seals_one_and_replay_no_write() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 - 1);
        let clock = clock_at(T0);

        let outcome = freeze_at(&conn, &clock, None).unwrap();
        assert!(
            matches!(outcome, NativeQueueFreezeOutcome::TicketExpired),
            "入口过期必须投影 not_sent（TicketExpired）：{outcome:?}"
        );
        assert_eq!(disposition(&conn).as_deref(), Some("expired"));
        assert_eq!(expired_ticket_rows(&conn), 1, "恰封印一行");
        assert_zero_business_writes(&conn);

        block_ticket_seal(&conn);
        let replay = freeze_at(&conn, &clock, None).unwrap();
        assert!(
            matches!(replay, NativeQueueFreezeOutcome::TicketExpired),
            "重放保持过期结论且不再写：{replay:?}"
        );
        assert_eq!(disposition(&conn).as_deref(), Some("expired"));
        assert_zero_business_writes(&conn);
    }

    /// 冻结入口已过期 + 写权撤销：必须先核写权，整事务回滚，
    /// 不得封印、不得投影 not_sent。
    #[test]
    fn nq_p14_freeze_entry_expired_write_revoked_refuses_without_sealing() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 - 1);
        seed_write_revoke(&conn, T0 - 10);
        let clock = clock_at(T0);

        let outcome = freeze_at(&conn, &clock, None).unwrap();
        assert!(
            !matches!(
                outcome,
                NativeQueueFreezeOutcome::TicketExpired | NativeQueueFreezeOutcome::Frozen(_)
            ),
            "失权且过期不得封印或投影 not_sent：{outcome:?}"
        );
        assert_eq!(disposition(&conn), None, "失权不得封印票据");
        assert_eq!(expired_ticket_rows(&conn), 0);
        assert_zero_business_writes(&conn);
    }

    /// 冻结入口已过期 + 封印失败：存储错误上抛，不得降级 not_sent。
    #[test]
    fn nq_p14_freeze_entry_expired_seal_failure_returns_error_not_not_sent() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 - 1);
        block_ticket_seal(&conn);
        let clock = clock_at(T0);

        let outcome = freeze_at(&conn, &clock, None);
        assert!(outcome.is_err(), "封印失败必须上抛存储错误：{outcome:?}");
        assert_eq!(disposition(&conn), None);
        assert_zero_business_writes(&conn);
    }

    // --------------------------------------------------------
    // 入口 4：慢读期间到期（冻结事务内两次时钟读数之间推进）
    // --------------------------------------------------------

    /// 慢读窗口内到期 + 有权：第二次时钟读数确认过期后恰封印一行。
    #[test]
    fn nq_p14_freeze_slow_read_expired_write_intact_seals_one_row() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 + 10); // 入口未到期
        let clock = clock_at(T0);

        let outcome = freeze_at(&conn, &clock, Some(T0 + SLOW_READ_ADVANCE_MS)).unwrap();
        assert!(
            matches!(outcome, NativeQueueFreezeOutcome::TicketExpired),
            "慢读期间到期必须封印并投影 not_sent：{outcome:?}"
        );
        assert_eq!(disposition(&conn).as_deref(), Some("expired"));
        assert_eq!(expired_ticket_rows(&conn), 1, "恰封印一行");
        assert_zero_business_writes(&conn);
    }

    /// 慢读窗口内到期 + 写权撤销：守卫回滚，不得封印、不得登记业务行。
    #[test]
    fn nq_p14_freeze_slow_read_expired_write_revoked_refuses_zero_write() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 + 10);
        seed_write_revoke(&conn, T0 - 10);
        let clock = clock_at(T0);

        let outcome = freeze_at(&conn, &clock, Some(T0 + SLOW_READ_ADVANCE_MS)).unwrap();
        assert!(
            matches!(outcome, NativeQueueFreezeOutcome::ClaimRefused),
            "慢读失权必须拒绝（ClaimRefused）：{outcome:?}"
        );
        assert_eq!(disposition(&conn), None);
        assert_zero_business_writes(&conn);
    }

    /// 慢读窗口内到期 + 封印失败：存储错误上抛，不得降级 not_sent。
    #[test]
    fn nq_p14_freeze_slow_read_expired_seal_failure_returns_error() {
        let conn = mem();
        seed_device(&conn, T0, 0);
        seed_ticket(&conn, T0 + 10);
        block_ticket_seal(&conn);
        let clock = clock_at(T0);

        let outcome = freeze_at(&conn, &clock, Some(T0 + SLOW_READ_ADVANCE_MS));
        assert!(outcome.is_err(), "封印失败必须上抛存储错误：{outcome:?}");
        assert_eq!(disposition(&conn), None);
        assert_zero_business_writes(&conn);
    }
}

// ============================================================
// Task 2 · 结案 CAS、完成证据与取消仲裁的 DAO 直测（设计 §2/§3、验收「P10」）
//
// 这些用例**直接**驱动 DAO：不经 HTTP、不经读者、不经父端对账，证明 DAO 自己
// 就把「陈旧预期锚 / 旧空 ID / 非法完成证据 / 水位边界 / 并发 CAS / 取消仲裁」
// 按契约处理，不依赖父端先拒绝。夹具手工插入原生队列行（冻结事务的完整资格链
// 由投递侧集成用例覆盖）。
// ============================================================

#[cfg(all(test, windows))]
mod task2_completion_cas_direct_tests {
    use super::*;

    const ACTION: &str = "nq-t2-cas-action";
    const DEVICE: &str = "nq-t2-cas-device";
    const THREAD: &str = "01a17628-1111-7def-8123-0000000000c1";
    /// 冻结水位（字节位置）：用户记录必须严格在其后。
    const WATERMARK_LEN: u64 = 1_000;
    /// 原用户记录末尾。
    const USER_END: u64 = 1_500;
    /// `TurnStarted` 记录末尾。
    const STARTED_END: u64 = 1_600;
    /// `TurnComplete` 记录末尾。
    const COMPLETE_END: u64 = 1_900;
    /// 首次观察落下的前缀字节摘要。
    const PREFIX_DIGEST: &str =
        "aa11bb22cc33dd44ee55ff6600112233445566778899aabbccddeeff0011223344";
    const TURN: &str = "turn_t2";
    const NOW: i64 = 1_700_000_000_000;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn
    }

    fn watermark() -> FormalWatermark {
        FormalWatermark {
            file_identity: (7, 11),
            file_created: 13,
            session_meta_id: THREAD.to_string(),
            file_len: WATERMARK_LEN,
            record_count: 3,
            prefix_sha256: [0x5a; 32],
        }
    }

    /// 直接插入 `codex_native_queue_actions` 行（夹具专用，不经冻结事务）。
    fn insert_facts(conn: &Connection, facts: &NativeQueueActionFacts) {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .unwrap();
        insert_native_queue_action_in_tx(&tx, facts, NOW).unwrap();
        tx.commit().unwrap();
    }

    /// 手工插入 `codex_actions` + `codex_native_queue_actions` 一对行。
    fn seed_action(conn: &Connection, phase: NativeQueuePhase) {
        conn.execute(
            "INSERT INTO codex_actions (action_id, device_id, device_name, thread_id, kind, \
             payload_hash, client_message_id, state, route, queued_text, signature_applied, \
             created_at, updated_at, compat_outstanding) \
             VALUES (?1, ?2, 'iPhone', ?3, 'send', 'payload-hash', 'cmid', 'accepted', \
             'desktop_native_queue', NULL, 0, ?4, ?4, 1)",
            params![ACTION, DEVICE, THREAD, NOW],
        )
        .unwrap();
        insert_facts(
            conn,
            &NativeQueueActionFacts {
                action_id: ACTION.to_string(),
                ticket_digest: "ticket-digest".to_string(),
                host_generation: "host:1:2".to_string(),
                package_version: "0.174.0".to_string(),
                cli_version: "0.174.0".to_string(),
                cli_path_digest: "cli-digest".to_string(),
                rollout_path_digest: "rollout-digest".to_string(),
                watermark: watermark(),
                phase,
                might_have_submitted: true,
                cli_queue_id: Some("qmsg_t2".to_string()),
                cli_exit_code: Some(0),
                observed_user_record_end: None,
                observed_turn_id: None,
                replied_record_end: None,
                reason_code: None,
            },
        );
    }

    /// 把行推进到已观察状态：落原用户位置 / 原 T / 原摘要（模拟父端首认领）。
    fn seed_observed(conn: &Connection, turn_id: Option<&str>, digest: &str) {
        conn.execute(
            "UPDATE codex_native_queue_actions SET phase='observed_in_thread', \
             observed_user_record_end=?2, observed_turn_id=?3 WHERE action_id=?1",
            params![ACTION, USER_END as i64, turn_id],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS codex_native_queue_observed_anchor (
                action_id     TEXT PRIMARY KEY REFERENCES codex_native_queue_actions(action_id) ON DELETE CASCADE,
                prefix_sha256 TEXT NOT NULL
             )",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_native_queue_observed_anchor(action_id, prefix_sha256) \
             VALUES (?1, ?2)",
            params![ACTION, digest],
        )
        .unwrap();
    }

    fn observed_row(conn: &Connection) -> NativeQueueActionFacts {
        read_native_queue_action_conn(conn, ACTION)
            .unwrap()
            .unwrap()
    }

    fn outstanding(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT compat_outstanding FROM codex_actions WHERE action_id=?1",
            [ACTION],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn completion<'a>(
        turn_id: Option<&'a str>,
        started_count: u32,
        complete_count: u32,
        formal_reply_count: u32,
    ) -> NativeQueueCompletionEvidence<'a> {
        NativeQueueCompletionEvidence {
            started_record_end: STARTED_END,
            complete_record_end: COMPLETE_END,
            turn_id,
            started_count,
            complete_count,
            formal_reply_count,
        }
    }

    fn evidence<'a>(
        expected_user_end: Option<u64>,
        expected_turn: Option<&'a str>,
        expected_digest: Option<&'a str>,
        completion: Option<NativeQueueCompletionEvidence<'a>>,
    ) -> NativeQueuePhaseEvidence<'a> {
        NativeQueuePhaseEvidence {
            // 结案守卫要求当次证据自带匹配用户位置（写侧不改写原锚）。
            observed_user_record_end: Some(USER_END),
            observed_turn_id: None,
            replied_record_end: None,
            reason_code: None,
            observed_prefix_digest: None,
            completion,
            expected_anchor: NativeQueueExpectedAnchor {
                observed_user_record_end: expected_user_end,
                observed_turn_id: expected_turn,
                observed_prefix_digest: expected_digest,
            },
        }
    }

    /// 一次合法结案调用（预期锚全部对上）。
    fn settle<'a>(conn: &Connection, c: NativeQueueCompletionEvidence<'a>, now: i64) -> bool {
        advance_native_queue_phase_conn(
            conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(Some(USER_END), Some(TURN), Some(PREFIX_DIGEST), Some(c)),
            now,
        )
        .unwrap()
    }

    fn assert_still_observed(conn: &Connection, label: &str) {
        let row = observed_row(conn);
        assert_eq!(
            row.phase,
            NativeQueuePhase::ObservedInThread,
            "{label}: 阶段不得推进"
        );
        assert_eq!(
            row.observed_user_record_end,
            Some(USER_END),
            "{label}: 原用户位置不得改写"
        );
        assert_eq!(row.replied_record_end, None, "{label}: 不得写入完成位置");
        assert_eq!(outstanding(conn), 1, "{label}: 屏障必须保持");
    }

    // --------------------------------------------------------
    // 1. 陈旧预期锚：CAS 0 行、不结案、不放闸
    // --------------------------------------------------------

    /// 调用者观察的原用户位置已过期（与当前行不符）→ CAS 0 行。
    #[test]
    fn nq_t2_cas_stale_expected_user_position_rejects_without_side_effects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);

        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(USER_END + 1), // 陈旧：比实际观察位置多 1
                Some(TURN),
                Some(PREFIX_DIGEST),
                Some(completion(Some(TURN), 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "陈旧预期锚必须 CAS 0 行");
        assert_eq!(
            observed_row(&conn).observed_turn_id.as_deref(),
            Some(TURN),
            "原 T 不得改写"
        );
        assert_still_observed(&conn, "陈旧原用户位置");
    }

    /// 陈旧的**原回合 ID**预期（实际已绑 `turn_t2`，调用者按空 ID 观察）→ 0 行。
    #[test]
    fn nq_t2_cas_stale_expected_turn_id_rejects_without_side_effects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);

        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(USER_END),
                None, // 陈旧：调用者以为还没绑 ID
                Some(PREFIX_DIGEST),
                Some(completion(Some(TURN), 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "陈旧原 T 预期必须 CAS 0 行");
        assert_still_observed(&conn, "陈旧原 T");
    }

    /// 陈旧的原字节摘要预期（与实际锚表不符）→ 0 行。
    #[test]
    fn nq_t2_cas_stale_expected_prefix_digest_rejects_without_side_effects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);

        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(USER_END),
                Some(TURN),
                Some("bb22cc33dd44ee55ff6600112233445566778899aabbccddeeff0011223344aa"),
                Some(completion(Some(TURN), 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "陈旧摘要预期必须 CAS 0 行");
        assert_still_observed(&conn, "陈旧摘要");
    }

    // --------------------------------------------------------
    // 2. 旧空 ID：拒绝（空串不是合法证明，也不得据其覆盖已有 ID）
    // --------------------------------------------------------

    /// 完成证据的 `turn_id` 为空串 → 拒绝。
    #[test]
    fn nq_t2_cas_empty_completion_turn_id_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, None, PREFIX_DIGEST); // 空 ID 的首次观察

        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(USER_END),
                None,
                Some(PREFIX_DIGEST),
                Some(completion(Some(""), 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "空完成 ID 必须拒绝");
        assert_eq!(observed_row(&conn).observed_turn_id, None, "空 ID 不得落库");
        assert_still_observed(&conn, "空完成 ID");
    }

    /// 完成证据缺 `turn_id`（`None`）→ 拒绝。
    #[test]
    fn nq_t2_cas_missing_completion_turn_id_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, None, PREFIX_DIGEST);

        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(USER_END),
                None,
                Some(PREFIX_DIGEST),
                Some(completion(None, 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "缺完成 ID 必须拒绝");
        assert_still_observed(&conn, "缺完成 ID");
    }

    /// 当前行已绑非空 ID，完成证据用另一个 ID → 拒绝且不改写原 ID。
    #[test]
    fn nq_t2_cas_different_completion_turn_id_rejects_and_keeps_bound_id() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);

        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(USER_END),
                Some(TURN),
                Some(PREFIX_DIGEST),
                Some(completion(Some("turn_other"), 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "异 ID 完成证据必须拒绝");
        assert_eq!(
            observed_row(&conn).observed_turn_id.as_deref(),
            Some(TURN),
            "原 ID 不被改写"
        );
        assert_still_observed(&conn, "异 ID");
    }

    /// 当前行 ID 是旧空字符串：空串不是合法证明，也不被完成证据覆盖 ——
    /// 该行无法结案（必须人工处置），屏障保持。
    #[test]
    fn nq_t2_cas_legacy_empty_bound_id_is_not_overwritten_or_released() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(""), PREFIX_DIGEST); // 旧库形态：空串 ID

        // 空串是最旧的坏形态：DAO 既不把它当「已绑」，也不允许拿它结案。
        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(USER_END),
                Some(""), // 调用者如实观察到空串锚
                Some(PREFIX_DIGEST),
                Some(completion(Some(TURN), 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        // 空串非 NULL，不会被 `CASE WHEN ... IS NULL` 覆盖；DAO 只在 NULL 时
        // 绑定新 T，因此该行无法结案（必须人工处置），这正是「不用旧空 ID 补缺」。
        assert!(!changed, "旧空串 ID 不得被完成证据覆盖后放闸");
        let row = observed_row(&conn);
        assert_eq!(row.phase, NativeQueuePhase::ObservedInThread);
        assert_eq!(
            row.observed_turn_id.as_deref(),
            Some(""),
            "空串原值不被改写"
        );
        assert_eq!(outstanding(&conn), 1);
    }

    // --------------------------------------------------------
    // 3. 非法完成证据：缺 Started / 多个 Started/Complete / 无正式回复
    // --------------------------------------------------------

    /// 缺 Started（`started_count = 0`）→ 拒绝。
    #[test]
    fn nq_t2_cas_missing_started_evidence_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        assert!(!settle(&conn, completion(Some(TURN), 0, 1, 1), NOW + 1));
        assert_still_observed(&conn, "缺 Started");
    }

    /// 多个 Started（`started_count = 2`）→ 歧义样本拒绝。
    #[test]
    fn nq_t2_cas_multiple_started_evidence_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        assert!(!settle(&conn, completion(Some(TURN), 2, 1, 1), NOW + 1));
        assert_still_observed(&conn, "多 Started");
    }

    /// 多个 Complete（`complete_count = 2`）→ 拒绝。
    #[test]
    fn nq_t2_cas_multiple_complete_evidence_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        assert!(!settle(&conn, completion(Some(TURN), 1, 2, 1), NOW + 1));
        assert_still_observed(&conn, "多 Complete");
    }

    /// 无正式回复（`formal_reply_count = 0`）→ 拒绝。
    #[test]
    fn nq_t2_cas_no_formal_reply_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        assert!(!settle(&conn, completion(Some(TURN), 1, 1, 0), NOW + 1));
        assert_still_observed(&conn, "零正式回复");
    }

    /// 完全缺完成证据（`completion = None`）→ 拒绝（不得据旧 ID 补缺结案）。
    #[test]
    fn nq_t2_cas_absent_completion_evidence_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(Some(USER_END), Some(TURN), Some(PREFIX_DIGEST), None),
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "缺完成证据不得结案");
        assert_still_observed(&conn, "缺完成证据");
    }

    // --------------------------------------------------------
    // 4. 水位边界：锚点恰好等于边界 / 超出边界
    // --------------------------------------------------------

    /// 原用户锚**恰好等于**冻结水位长度 → 违反 `watermark.file_len < user_end`
    /// → 拒绝。
    #[test]
    fn nq_t2_cas_user_end_equal_to_watermark_boundary_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        // 伪造「用户记录末尾就在冻结水位上」的持久行。
        conn.execute(
            "UPDATE codex_native_queue_actions SET observed_user_record_end=?2 \
             WHERE action_id=?1",
            params![ACTION, WATERMARK_LEN as i64],
        )
        .unwrap();

        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(WATERMARK_LEN), // 恰好等于边界
                Some(TURN),
                Some(PREFIX_DIGEST),
                Some(completion(Some(TURN), 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "锚点等于水位边界必须拒绝（要求严格大于）");
        let row = observed_row(&conn);
        assert_eq!(row.phase, NativeQueuePhase::ObservedInThread);
        assert_eq!(row.replied_record_end, None);
        assert_eq!(outstanding(&conn), 1);
    }

    /// 用户锚超出水位（合法），但 `TurnStarted` **恰好等于**水位边界 →
    /// 违反 `watermark.file_len < started_end` → 拒绝。
    #[test]
    fn nq_t2_cas_started_end_at_watermark_boundary_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        let mut c = completion(Some(TURN), 1, 1, 1);
        c.started_record_end = WATERMARK_LEN;
        assert!(!settle(&conn, c, NOW + 1));
        assert_still_observed(&conn, "Started 恰在边界");
    }

    /// 完成记录不晚于 Started 位置 → 违反 `started_end < complete_end` → 拒绝。
    #[test]
    fn nq_t2_cas_complete_end_not_after_started_end_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        let mut c = completion(Some(TURN), 1, 1, 1);
        c.complete_record_end = STARTED_END; // 不晚于 Started
        assert!(!settle(&conn, c, NOW + 1));
        assert_still_observed(&conn, "完成不晚于开始");
    }

    /// 完成记录不晚于 `max(user_end, started_end)` → 拒绝。
    #[test]
    fn nq_t2_cas_complete_end_not_after_user_end_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        let mut c = completion(Some(TURN), 1, 1, 1);
        // started 在用户之后（晚起回合），complete 落在两者之间。
        c.started_record_end = WATERMARK_LEN + 100;
        c.complete_record_end = USER_END;
        assert!(!settle(&conn, c, NOW + 1));
        assert_still_observed(&conn, "完成未越过用户末尾");
    }

    /// 用户锚**超出**水位 1 字节（边界之上）且完成越过两者 → 按契约允许结案
    /// （水位边界只要求严格大于，不要求落在样本尾）。
    #[test]
    fn nq_t2_cas_user_end_one_byte_past_watermark_is_accepted() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        // 观察位置 = 水位 + 1（> 边界），摘要仍与锚表一致。
        conn.execute(
            "UPDATE codex_native_queue_actions SET phase='observed_in_thread',              observed_user_record_end=?2, observed_turn_id=?3 WHERE action_id=?1",
            params![ACTION, (WATERMARK_LEN + 1) as i64, TURN],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS codex_native_queue_observed_anchor (
                action_id     TEXT PRIMARY KEY REFERENCES codex_native_queue_actions(action_id) ON DELETE CASCADE,
                prefix_sha256 TEXT NOT NULL
             )",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_native_queue_observed_anchor(action_id, prefix_sha256)              VALUES (?1, ?2)",
            params![ACTION, PREFIX_DIGEST],
        )
        .unwrap();

        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::ObservedInThread,
            NativeQueuePhase::RepliedCompleted,
            &evidence(
                Some(WATERMARK_LEN + 1), // 边界之上
                Some(TURN),
                Some(PREFIX_DIGEST),
                Some(completion(Some(TURN), 1, 1, 1)),
            ),
            NOW + 1,
        )
        .unwrap();
        assert!(changed, "水位边界之上 1 字节必须按契约允许结案");
        assert_eq!(
            observed_row(&conn).phase,
            NativeQueuePhase::RepliedCompleted
        );
        assert_eq!(outstanding(&conn), 0);
    }

    /// 合法边界（严格越过水位、完成晚于 `max(user, started)`）→ 结案成功；
    /// 原用户位置 / 原 T / 原摘要**不被覆盖**，恰放闸一次。
    #[test]
    fn nq_t2_cas_valid_completion_keeps_anchor_and_releases_barrier_once() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        seed_observed(&conn, Some(TURN), PREFIX_DIGEST);

        assert!(settle(&conn, completion(Some(TURN), 1, 1, 1), NOW + 1));
        let row = observed_row(&conn);
        assert_eq!(row.phase, NativeQueuePhase::RepliedCompleted);
        assert_eq!(
            row.observed_user_record_end,
            Some(USER_END),
            "原位置不被改写"
        );
        assert_eq!(row.observed_turn_id.as_deref(), Some(TURN), "原 T 不被改写");
        assert_eq!(
            row.replied_record_end,
            Some(COMPLETE_END),
            "结案位置用 complete_end"
        );
        assert_eq!(outstanding(&conn), 0, "仅合法完成放闸");
        assert_eq!(
            read_native_queue_observed_prefix_digest_conn(&conn, ACTION)
                .unwrap()
                .as_deref(),
            Some(PREFIX_DIGEST),
            "原字节锚不被覆盖"
        );
        // 同票重放：阶段已推进 → 0 行，不重复放闸/写回执。
        assert!(!settle(&conn, completion(Some(TURN), 1, 1, 1), NOW + 2));
        assert_eq!(observed_row(&conn).replied_record_end, Some(COMPLETE_END));
        assert_eq!(outstanding(&conn), 0);
    }

    /// 首次认领（`queued_waiting → observed_in_thread`）在**同一事务**落
    /// 用户位置 + 原字节摘要；缺摘要 → 不推进（不留半截 observed）。
    #[test]
    fn nq_t2_cas_first_claim_without_digest_rejects() {
        let conn = mem();
        seed_action(&conn, NativeQueuePhase::QueuedWaiting);
        let changed = advance_native_queue_phase_conn(
            &conn,
            ACTION,
            NativeQueuePhase::QueuedWaiting,
            NativeQueuePhase::ObservedInThread,
            &NativeQueuePhaseEvidence {
                observed_user_record_end: Some(USER_END),
                observed_turn_id: Some(TURN),
                replied_record_end: None,
                reason_code: None,
                observed_prefix_digest: None,
                completion: None,
                expected_anchor: NativeQueueExpectedAnchor::default(),
            },
            NOW + 1,
        )
        .unwrap();
        assert!(!changed, "首次认领缺摘要不得推进");
        let row = observed_row(&conn);
        assert_eq!(row.phase, NativeQueuePhase::QueuedWaiting);
        assert_eq!(row.observed_user_record_end, None);
        assert_eq!(
            read_native_queue_observed_prefix_digest_conn(&conn, ACTION).unwrap(),
            None
        );
    }

    // --------------------------------------------------------
    // 5. 并发 CAS 竞争：两方同时结案只有一方成功
    // --------------------------------------------------------

    /// 两个**独立连接**（同一磁盘库）并发用同一份合法证据结案：恰一方成功，
    /// 另一方 0 行；原行只收敛一次、屏障只放一次。
    #[test]
    fn nq_t2_cas_concurrent_settle_only_one_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nq-cas.db");
        {
            let conn = Connection::open(&path).unwrap();
            crate::database::schema::init(&conn).unwrap();
            crate::database::migration::migrate(&conn).unwrap();
            seed_action(&conn, NativeQueuePhase::QueuedWaiting);
            seed_observed(&conn, Some(TURN), PREFIX_DIGEST);
        }

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for index in 0..2u32 {
            let path = path.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let conn = Connection::open(&path).unwrap();
                conn.busy_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
                let evidence = NativeQueuePhaseEvidence {
                    observed_user_record_end: Some(USER_END),
                    observed_turn_id: None,
                    replied_record_end: None,
                    reason_code: None,
                    observed_prefix_digest: None,
                    completion: Some(NativeQueueCompletionEvidence {
                        started_record_end: STARTED_END,
                        complete_record_end: COMPLETE_END,
                        turn_id: Some(TURN),
                        started_count: 1,
                        complete_count: 1,
                        formal_reply_count: 1,
                    }),
                    expected_anchor: NativeQueueExpectedAnchor {
                        observed_user_record_end: Some(USER_END),
                        observed_turn_id: Some(TURN),
                        observed_prefix_digest: Some(PREFIX_DIGEST),
                    },
                };
                barrier.wait();
                let result = advance_native_queue_phase_conn(
                    &conn,
                    ACTION,
                    NativeQueuePhase::ObservedInThread,
                    NativeQueuePhase::RepliedCompleted,
                    &evidence,
                    NOW + 1 + i64::from(index),
                );
                matches!(result, Ok(true))
            }));
        }
        let mut wins = 0usize;
        for handle in handles {
            if handle.join().unwrap() {
                wins += 1;
            }
        }
        assert_eq!(wins, 1, "并发结案必须恰一方成功");

        let conn = Connection::open(&path).unwrap();
        let row = observed_row(&conn);
        assert_eq!(row.phase, NativeQueuePhase::RepliedCompleted);
        assert_eq!(row.replied_record_end, Some(COMPLETE_END));
        assert_eq!(outstanding(&conn), 0, "屏障只放一次且已放");
    }

    // --------------------------------------------------------
    // 6. 冻结事务的取消仲裁：取消先赢 ⇒ 整事务回滚（无半状态）
    // --------------------------------------------------------

    const FREEZE_ACTION: &str = "nq-t2-cancel-action";
    const FREEZE_DEVICE: &str = "nq-t2-cancel-device";
    const FREEZE_THREAD: &str = "01a17628-1111-7def-8123-0000000000c2";
    const FREEZE_DIGEST: &str = "6a09e667f3bcc909bb2fd4c1e0e6b7f5d1f2e3a4b5c6d7e8f9a0b1c2d3e4f5a6";
    const FREEZE_GENERATION: &str =
        "OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0:4242:638000000000000000";
    const FREEZE_PACKAGE: &str = "0.174.0-alpha.17";

    fn seed_freeze_fixture(conn: &Connection) {
        conn.execute(
            "INSERT OR IGNORE INTO remote_devices (id, name, last_seen_at, revoked) \
             VALUES (?1, 'iPhone', ?2, 0)",
            params![FREEZE_DEVICE, NOW],
        )
        .unwrap();
        crate::database::dao::codex_actions::mint_native_queue_ticket_conn(
            conn,
            &NativeQueueTicketIdentity {
                action_id: FREEZE_ACTION,
                digest: FREEZE_DIGEST,
                device_id: FREEZE_DEVICE,
                thread_id: FREEZE_THREAD,
                host_id: crate::remote::codex_native_queue::HOST_ID,
            },
            FREEZE_GENERATION,
            FREEZE_PACKAGE,
            FREEZE_PACKAGE,
            NOW + 60_000,
        )
        .unwrap();
    }

    /// 冻结请求：`cancel_from_call = Some(n)` 让取消从第 n 次观察起生效
    /// （1 = 首次写之前，2 = claim 之后，3 = 最终提交防线）；`None` = 从不取消。
    fn freeze_with_cancel(
        conn: &Connection,
        cancel_from_call: Option<u32>,
    ) -> rusqlite::Result<NativeQueueFreezeOutcome> {
        freeze_with_cancel_mode(conn, cancel_from_call, false)
    }

    fn freeze_with_cancel_mode(
        conn: &Connection,
        cancel_from_call: Option<u32>,
        claimed_local: bool,
    ) -> rusqlite::Result<NativeQueueFreezeOutcome> {
        let approved = |_: &Connection| true;
        let now_source = || NOW;
        let watermark = FormalWatermark {
            file_identity: (7, 11),
            file_created: 13,
            session_meta_id: FREEZE_THREAD.to_string(),
            file_len: 0,
            record_count: 0,
            prefix_sha256: [0u8; 32],
        };
        // 第 1 次观察 = 首写之前；第 2 次 = claim 之后、CAS 之前；
        // 第 3 次 = 两行登记之后、提交之前。
        let checks = std::cell::Cell::new(0u32);
        let cancelled_gate = move || {
            checks.set(checks.get() + 1);
            cancel_from_call.is_some_and(|from| checks.get() >= from)
        };
        // 具名绑定：闭包临时值必须活过整个请求借用。
        let watermark_current = || true;
        let request = NativeQueueFreezeRequest {
            action_id: FREEZE_ACTION,
            device_id: FREEZE_DEVICE,
            device_name: "iPhone",
            thread_id: FREEZE_THREAD,
            ticket_digest: FREEZE_DIGEST,
            host_id: crate::remote::codex_native_queue::HOST_ID,
            payload_hash: "cancel-payload-hash",
            signature_applied: Some(false),
            host_generation: FREEZE_GENERATION,
            package_version: FREEZE_PACKAGE,
            cli_version: FREEZE_PACKAGE,
            cli_path_digest: "cancel-cli-path-digest",
            rollout_path_digest: "cancel-rollout-path-digest",
            watermark: &watermark,
            now_source: &now_source,
            approved: &approved,
            watermark_current: Some(&watermark_current),
            watermark_precheck: None,
            cancelled: &cancelled_gate,
        };
        if claimed_local {
            freeze_claimed_local_native_queue_action_conn(conn, &request)
        } else {
            freeze_native_queue_action_conn(conn, &request)
        }
    }

    fn assert_freeze_rolled_back(conn: &Connection, label: &str) {
        let actions: i64 = conn
            .query_row("SELECT count(*) FROM codex_actions", [], |r| r.get(0))
            .unwrap();
        let nq: i64 = conn
            .query_row("SELECT count(*) FROM codex_native_queue_actions", [], |r| {
                r.get(0)
            })
            .unwrap();
        let audits: i64 = conn
            .query_row("SELECT count(*) FROM write_audit", [], |r| r.get(0))
            .unwrap();
        let disposition: Option<String> = conn
            .query_row(
                "SELECT disposition FROM codex_native_queue_ticket WHERE action_id=?1",
                [FREEZE_ACTION],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .unwrap()
            .flatten();
        let claim: Option<i64> = conn
            .query_row(
                "SELECT claimed_at FROM codex_write_revoke WHERE action_id=?1",
                [FREEZE_ACTION],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(actions, 0, "{label}: 不得登记业务动作");
        assert_eq!(nq, 0, "{label}: 不得登记原生队列事实");
        assert_eq!(audits, 0, "{label}: 不得写审计");
        assert_eq!(disposition, None, "{label}: 票据不得被消费");
        assert_eq!(claim, None, "{label}: claim 行必须随事务回滚");
    }

    /// 取消在**首次写之前**即已生效 → `Cancelled`，整事务回滚。
    #[test]
    fn nq_t2_freeze_cancelled_before_first_write_rolls_back_entirely() {
        let conn = mem();
        seed_freeze_fixture(&conn);
        let outcome = freeze_with_cancel(&conn, Some(1)).unwrap();
        assert!(
            matches!(outcome, NativeQueueFreezeOutcome::Cancelled),
            "取消先赢必须返回 Cancelled：{outcome:?}"
        );
        assert_freeze_rolled_back(&conn, "首写前取消");
    }

    /// 取消在 **claim 之后、提交之前**才生效 → 仍 `Cancelled`，整事务回滚
    /// （不留「已 claim 但无票据/无动作行」的半状态）。
    #[test]
    fn nq_t2_freeze_cancelled_after_claim_rolls_back_entirely() {
        let conn = mem();
        seed_freeze_fixture(&conn);
        let outcome = freeze_with_cancel(&conn, Some(2)).unwrap();
        assert!(
            matches!(outcome, NativeQueueFreezeOutcome::Cancelled),
            "claim 后取消必须仍返回 Cancelled：{outcome:?}"
        );
        assert_freeze_rolled_back(&conn, "claim 后取消");
        // 取消回滚后同票仍可被下一次正常冻结使用（无半消费）。
        let outcome = freeze_with_cancel(&conn, None).unwrap();
        assert!(
            matches!(outcome, NativeQueueFreezeOutcome::Frozen(_)),
            "取消回滚后同票可重新冻结：{outcome:?}"
        );
    }

    /// 取消在**两行已登记、提交之前**的最终防线才生效 → 仍整事务回滚：
    /// 不留「已登记票据 + 已有动作行但无屏障」的半状态。
    #[test]
    fn nq_t2_freeze_cancelled_before_commit_rolls_back_entirely() {
        let conn = mem();
        seed_freeze_fixture(&conn);
        let outcome = freeze_with_cancel(&conn, Some(3)).unwrap();
        assert!(
            matches!(outcome, NativeQueueFreezeOutcome::Cancelled),
            "提交前取消必须返回 Cancelled：{outcome:?}"
        );
        assert_freeze_rolled_back(&conn, "提交前取消");
    }

    /// 无取消时正常冻结成功（提交后取消不撤销已提交事实——由投递侧的结算
    /// 所有权按 unknown 收敛，不在 DAO 回滚）。
    #[test]
    fn nq_t2_freeze_without_cancel_commits() {
        let conn = mem();
        seed_freeze_fixture(&conn);
        let outcome = freeze_with_cancel(&conn, None).unwrap();
        let NativeQueueFreezeOutcome::Frozen(frozen) = outcome else {
            panic!("正常冻结必须提交：{outcome:?}");
        };
        assert_eq!(frozen.facts.phase, NativeQueuePhase::AboutToSpawn);
        assert!(frozen.facts.might_have_submitted);
        let actions: i64 = conn
            .query_row("SELECT count(*) FROM codex_actions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(actions, 1);
    }

    #[test]
    fn stop239_native_queue_freeze_and_local_flush_both_stop_at_review_hold() {
        let conn = mem();
        seed_freeze_fixture(&conn);
        crate::database::dao::codex_actions::set_queue_pause_conn(
            &conn,
            FREEZE_THREAD,
            "windows_stop_review",
            "review",
            Some("turn"),
            NOW,
        )
        .unwrap();
        let before = conn.total_changes();
        assert!(matches!(
            freeze_with_cancel(&conn, None).unwrap(),
            NativeQueueFreezeOutcome::QueuePaused
        ));
        assert_eq!(before, conn.total_changes());
        assert_freeze_rolled_back(&conn, "Stop review protects remote freeze");
        conn.execute(
            "INSERT INTO codex_actions(action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,queued_text,created_at,updated_at)
             VALUES(?1,?2,'iPhone',?3,'send','h','cm','queued','desktop_native_queue','text',?4,?4)",
            params![FREEZE_ACTION,FREEZE_DEVICE,FREEZE_THREAD,NOW],
        ).unwrap();
        let before = conn.total_changes();
        assert!(matches!(
            freeze_with_cancel_mode(&conn, None, true).unwrap(),
            NativeQueueFreezeOutcome::QueuePaused
        ));
        assert_eq!(before, conn.total_changes());
        let state: String = conn
            .query_row(
                "SELECT state FROM codex_actions WHERE action_id=?1",
                [FREEZE_ACTION],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "queued");
        assert_eq!(
            conn.query_row("SELECT count(*) FROM codex_write_revoke", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM codex_native_queue_actions", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[cfg(feature = "codex-ordinary-native")]
    #[test]
    fn stop239_scoped_verified_resume_reopens_native_fifo_only_after_manual_hold_cleared() {
        use crate::database::dao::codex_actions::{
            clear_queue_pause_owned_conn, native_queue_dispatch_barrier_conn,
            next_native_queue_local_conn, queue_pause_conn, set_queue_pause_conn,
        };
        use crate::database::dao::codex_windows_stop_attempt::{
            prepare_native_fifo_review_fixture, resume_native_fifo_review_fixture,
        };
        let conn = mem();
        seed_freeze_fixture(&conn);
        let a = FREEZE_ACTION;
        let b = "native-fifo-B";
        for action in [a, b] {
            conn.execute(
                "INSERT INTO codex_actions(action_id,device_id,device_name,thread_id,kind,payload_hash,client_message_id,state,route,queued_text,created_at,updated_at)
                 VALUES(?1,?2,'iPhone',?3,'send','h',?1,'queued','desktop_native_queue',?1,?4,?4)",
                params![action,FREEZE_DEVICE,FREEZE_THREAD,NOW],
            ).unwrap();
        }
        set_queue_pause_conn(
            &conn,
            FREEZE_THREAD,
            "manual",
            "manual-first",
            None,
            NOW - 1,
        )
        .unwrap();
        let (attempt, proof) = prepare_native_fifo_review_fixture(&conn, FREEZE_THREAD);

        // These are the actual ordinary scheduler's two guard queries and FIFO
        // head lookup. Native CLI itself is not run in this DAO fixture.
        let eligible = || {
            if queue_pause_conn(&conn, FREEZE_THREAD).unwrap().is_some()
                || native_queue_dispatch_barrier_conn(&conn, FREEZE_THREAD).unwrap()
            {
                None
            } else {
                next_native_queue_local_conn(&conn, FREEZE_THREAD)
                    .unwrap()
                    .map(|row| row.action_id)
            }
        };
        assert!(
            eligible().is_none(),
            "review plus manual holds block both A/B"
        );
        resume_native_fifo_review_fixture(&conn, &attempt, proof);
        assert_eq!(
            queue_pause_conn(&conn, FREEZE_THREAD)
                .unwrap()
                .unwrap()
                .2
                .as_deref(),
            Some("manual-first")
        );
        assert!(
            eligible().is_none(),
            "scoped resume does not remove manual hold"
        );
        assert!(clear_queue_pause_owned_conn(&conn, FREEZE_THREAD, "manual-first").unwrap());

        let freeze = |action: &str| {
            let watermark = FormalWatermark {
                file_identity: (7, 11),
                file_created: 13,
                session_meta_id: FREEZE_THREAD.into(),
                file_len: 0,
                record_count: 0,
                prefix_sha256: [0; 32],
            };
            let now = || NOW;
            let approved = |_: &Connection| true;
            let cancelled = || false;
            freeze_claimed_local_native_queue_action_conn(
                &conn,
                &NativeQueueFreezeRequest {
                    action_id: action,
                    device_id: FREEZE_DEVICE,
                    device_name: "iPhone",
                    thread_id: FREEZE_THREAD,
                    ticket_digest: FREEZE_DIGEST,
                    host_id: crate::remote::codex_native_queue::HOST_ID,
                    payload_hash: "payload",
                    signature_applied: Some(false),
                    host_generation: FREEZE_GENERATION,
                    package_version: FREEZE_PACKAGE,
                    cli_version: FREEZE_PACKAGE,
                    cli_path_digest: "cli-digest",
                    rollout_path_digest: "rollout-digest",
                    watermark: &watermark,
                    now_source: &now,
                    approved: &approved,
                    watermark_current: None,
                    watermark_precheck: Some(WatermarkPrecheck {
                        passed: true,
                        host_generation: FREEZE_GENERATION,
                        thread_id: FREEZE_THREAD,
                        checked_at_mono_ms: monotonic_ms(),
                        max_age_ms: 2000,
                    }),
                    cancelled: &cancelled,
                },
            )
            .unwrap()
        };
        let digest = "a".repeat(64);
        let settle_and_complete = |action: &str, turn: &str| {
            let receipt = NativeQueueSettleFacts {
                phase: NativeQueuePhase::QueuedWaiting,
                cli_exit_code: Some(0),
                cli_queue_id: Some(action),
                reason_code: None,
            };
            assert_eq!(
                settle_native_queue_conn(&conn, action, &receipt, NOW).unwrap(),
                1
            );
            assert_eq!(
                settle_native_queue_conn(&conn, action, &receipt, NOW).unwrap(),
                0,
                "replayed CLI receipt"
            );
            assert!(
                eligible().is_none(),
                "accepted receipt alone cannot release next head"
            );
            assert!(advance_native_queue_phase_conn(
                &conn,
                action,
                NativeQueuePhase::QueuedWaiting,
                NativeQueuePhase::ObservedInThread,
                &NativeQueuePhaseEvidence {
                    observed_user_record_end: Some(10),
                    observed_turn_id: Some(turn),
                    observed_prefix_digest: Some(&digest),
                    ..NativeQueuePhaseEvidence::default()
                },
                NOW
            )
            .unwrap());
            assert!(advance_native_queue_phase_conn(
                &conn,
                action,
                NativeQueuePhase::ObservedInThread,
                NativeQueuePhase::RepliedCompleted,
                &NativeQueuePhaseEvidence {
                    observed_user_record_end: Some(10),
                    expected_anchor: NativeQueueExpectedAnchor {
                        observed_user_record_end: Some(10),
                        observed_turn_id: Some(turn),
                        observed_prefix_digest: Some(&digest),
                    },
                    completion: Some(NativeQueueCompletionEvidence {
                        started_record_end: 20,
                        complete_record_end: 30,
                        turn_id: Some(turn),
                        started_count: 1,
                        complete_count: 1,
                        formal_reply_count: 1
                    }),
                    ..NativeQueuePhaseEvidence::default()
                },
                NOW
            )
            .unwrap());
        };
        // Track actual DAO freeze winners and their accepted/terminal receipts.
        for (next, turn) in [(a, "turn-A"), (b, "turn-B")] {
            assert_eq!(eligible().as_deref(), Some(next));
            assert!(matches!(freeze(next), NativeQueueFreezeOutcome::Frozen(_)));
            assert!(eligible().is_none(), "reserved writer is a barrier");
            settle_and_complete(next, turn);
        }
        assert!(eligible().is_none());
        assert_eq!(conn.query_row(
            "SELECT count(*) FROM codex_actions a JOIN codex_native_queue_actions n ON n.action_id=a.action_id WHERE a.state='accepted' AND n.phase='replied_completed'",
            [],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM write_audit WHERE result='reserved'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
    }
}
