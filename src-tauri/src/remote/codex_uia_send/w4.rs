//! W4 只由 Windows 调试候选的本机验收入口启动。手机侧钩子只提交动作证据，
//! 不接触工作线程的命令通道，不选择 provider，也不触发清稿。
#![cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]

use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use sha2::{Digest, Sha256};
use tokio::sync::{oneshot, OwnedMutexGuard};

#[cfg(not(any(test, feature = "uia-e2e")))]
use super::build_expected_target;
use super::{
    candidate_enabled, observation_allows_write, uia_host_single_flight, uia_unsettled_response,
};
use crate::database::dao::codex_actions::UiaTicketIdentity;
// 统一结案事务的判定结果（DAO 同一 IMMEDIATE 事务内产出）。
pub(crate) use crate::database::dao::codex_actions::UiaW4Resolution;
use crate::remote::codex_uia_scope::{self, UiaScopePolicy};
use crate::remote::pairing::DeviceStore;
use crate::services::codex_control::queue::{now_ms, ActionStore};
#[cfg(not(any(test, feature = "uia-e2e")))]
use crate::services::codex_desktop_ipc::types::ThreadKey;
use crate::services::codex_desktop_ipc::types::{
    new_uuid, ActionReceipt, ActionState, ControlRoute, Delivery,
};
use crate::services::codex_desktop_uia_proof::{
    preflight_target_with_lineage, prove_target_with_lineage, ApprovedWindow, ExpectedTarget,
    IndexLineage, PreflightOutcome, ProofOutcome, ReadOnlyIndex, WindowSample,
};
use crate::services::codex_desktop_uia_support::VerifiedHistoryStamp;
#[cfg(not(any(test, feature = "uia-e2e")))]
use crate::services::codex_desktop_uia_support::{latest_turn_running, read_index_scoped};
use crate::services::codex_desktop_uia_windows::{
    real::{ClearTestDraftOutcome, WindowsUiaRealProvider},
    DraftState, ForegroundCheck, UiaError, WindowObservation, WindowsUiaProvider,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrepareOutcome {
    NotCalled,
    HostBusy,
    DraftUnconfirmed,
    Prepared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClearOutcome {
    NotCalled,
    OutcomeUnknown,
    ClearedUnconfirmed,
    ConfirmedEmpty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartError {
    NotCandidate,
    AlreadyStarted,
    WorkerUnavailable,
}

/// W4 已绑定 POST 的**只读验拒发**结果。
///
/// wire 码（由 `codex_uia_send` 的 W4 短路分支持久到 NotSent 回执）：
/// * [`DraftPresent`](Self::DraftPresent) → `uia_draft_present`（本轮桌面稿仍在，
///   零副作用拒绝；读回后可授权本机清一次）；
/// * [`DraftMissing`](Self::DraftMissing) → `uia_draft_missing`（稿已消失/被改）；
/// * [`DraftExpired`](Self::DraftExpired) → `uia_prepare_expired`（批准/票据/
///   作用域已过期失效）；
/// * [`BindingLost`](Self::BindingLost) → `uia_binding_lost`（Round 已不是本轮
///   BoundPost、动作/线程/正文摘要不匹配，或协调器已不可用）；
/// * [`Unknown`](Self::Unknown) → `uia_post_unverified`（前台/窗口/线程 prove/
///   编辑器身份/附件等证据变动，无法确认本轮桌面稿）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum W4BoundPostVerdict {
    DraftPresent,
    DraftMissing,
    DraftExpired,
    BindingLost,
    Unknown,
}

#[derive(Clone, PartialEq, Eq)]
struct Approval {
    device_id: String,
    thread_a: String,
    phone_digest: [u8; 32],
    /// 准备时冻结的唯一服务端 actionId；后续 POST 必须与它完全一致。
    frozen_action_id: String,
    /// T6 P1-1：prepare 从用途行读出的完整冻结元组。verify/clear 必须逐项复核，
    /// 手机无权在绑定后替换代际/修订/用途修订。
    purpose_revision: i64,
    draft_generation: String,
    draft_revision: i64,
    ticket_digest: String,
    expires_at: i64,
    deadline: Instant,
}

struct Action {
    approval: Approval,
    id: String,
}

enum Round {
    Inactive,
    Expired,
    AwaitingPost(Approval),
    BoundPost(Action),
    Authorized(Action),
}

struct Shared {
    store: Arc<ActionStore>,
    round: Mutex<Round>,
}

struct Coordinator {
    shared: Arc<Shared>,
    local: mpsc::Sender<LocalCommand>,
}

static HOST: Mutex<Option<Coordinator>> = Mutex::new(None);

enum LocalCommand {
    Prepare(String, [u8; 32], Instant, oneshot::Sender<PrepareOutcome>),
    Clear(Instant, oneshot::Sender<ClearOutcome>),
    VerifyBoundPost {
        action_id: String,
        thread_id: String,
        payload_digest: [u8; 32],
        reply: mpsc::SyncSender<W4BoundPostVerdict>,
    },
}

/// W4 实际需要的桌面 provider 子集。
///
/// 生产实现只在 worker 线程内构造真实 COM；测试通过
/// [`install_test_w4_hooks`] 安装脚本化实现。测试进程未安装注入时
/// [`desktop_inventory`] 返回 `None`，`prepare` fail-closed，绝不构造真实 COM。
trait W4DesktopProvider {
    fn locate_host_window(&self) -> Result<ApprovedWindow, UiaError>;
    fn foreground_check(&self, approved: &ApprovedWindow) -> Result<ForegroundCheck, UiaError>;
    fn sample_window(&self, approved: &ApprovedWindow) -> Result<WindowObservation, UiaError>;
    fn sample_window_expecting(
        &self,
        approved: &ApprovedWindow,
        expected_text: &str,
    ) -> Result<WindowObservation, UiaError>;
    fn fill_once(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        final_guard: &dyn Fn() -> Result<(), UiaError>,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<(), UiaError>;
    fn clear_exact(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        expected_text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        final_guard: &dyn Fn() -> Result<(), UiaError>,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<ClearTestDraftOutcome, UiaError>;
}

/// 生产适配器：worker 线程内持有真实 COM provider，行为与原实现一致。
struct RealW4Provider(WindowsUiaRealProvider);

impl W4DesktopProvider for RealW4Provider {
    fn locate_host_window(&self) -> Result<ApprovedWindow, UiaError> {
        self.0.locate_host_window()
    }

    fn foreground_check(&self, approved: &ApprovedWindow) -> Result<ForegroundCheck, UiaError> {
        self.0.foreground_check(approved)
    }

    fn sample_window(&self, approved: &ApprovedWindow) -> Result<WindowObservation, UiaError> {
        self.0.sample_window(approved)
    }

    fn sample_window_expecting(
        &self,
        approved: &ApprovedWindow,
        expected_text: &str,
    ) -> Result<WindowObservation, UiaError> {
        self.0.sample_window_expecting(approved, expected_text)
    }

    fn fill_once(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        final_guard: &dyn Fn() -> Result<(), UiaError>,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<(), UiaError> {
        self.0.fill_once_with_final_guard(
            approved,
            editor_identity,
            text,
            verify_thread,
            final_guard,
            with_permit,
        )
    }

    fn clear_exact(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        expected_text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        final_guard: &dyn Fn() -> Result<(), UiaError>,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<ClearTestDraftOutcome, UiaError> {
        self.0.clear_test_draft_outcome_with_write_gate(
            approved,
            editor_identity,
            expected_text,
            verify_thread,
            final_guard,
            with_permit,
        )
    }
}

/// 仅测试/回环宿主：W4 的非桌面依赖（索引/批准目标/空闲证据）也由同一脚本
/// 提供，否则 prepare 会读真实 `~/.codex`。
#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
pub(crate) struct TestW4Hooks {
    pub provider: Arc<super::uia_test_support::ScriptedUiaProvider>,
    pub index: Arc<Mutex<ReadOnlyIndex>>,
    pub lineage: IndexLineage,
    pub expected: ExpectedTarget,
    pub idle: bool,
}

#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
static TEST_W4_HOOKS: Mutex<Option<Arc<TestW4Hooks>>> = Mutex::new(None);

#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
fn test_w4_hooks() -> Option<Arc<TestW4Hooks>> {
    TEST_W4_HOOKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// 安装脚本化 W4 后端；drop 清除。测试未安装时 prepare/clear fail-closed。
#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
pub(crate) struct TestW4HooksGuard;

#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
impl Drop for TestW4HooksGuard {
    fn drop(&mut self) {
        *TEST_W4_HOOKS
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }
}

#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
pub(crate) fn install_test_w4_hooks(
    provider: Arc<super::uia_test_support::ScriptedUiaProvider>,
    index: Arc<Mutex<ReadOnlyIndex>>,
    lineage: IndexLineage,
    expected: ExpectedTarget,
) -> TestW4HooksGuard {
    *TEST_W4_HOOKS
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(Arc::new(TestW4Hooks {
        provider,
        index,
        lineage,
        expected,
        idle: true,
    }));
    TestW4HooksGuard
}

/// 仅测试/回环宿主：结束上一轮的 coordinator（丢弃 sender 让 worker 退出），
/// 让同一进程内的多个 W4 用例各自从 `Inactive` 开始。
#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
pub(crate) fn reset_local_for_test() {
    if let Ok(mut host) = HOST.lock() {
        *host = None;
    }
}

#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
struct ScriptedW4Provider(Arc<super::uia_test_support::ScriptedUiaProvider>);

#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
impl W4DesktopProvider for ScriptedW4Provider {
    fn locate_host_window(&self) -> Result<ApprovedWindow, UiaError> {
        Ok(self.0.approved())
    }

    fn foreground_check(&self, _: &ApprovedWindow) -> Result<ForegroundCheck, UiaError> {
        Ok(ForegroundCheck::AlreadyForeground)
    }

    fn sample_window(&self, approved: &ApprovedWindow) -> Result<WindowObservation, UiaError> {
        self.0.sample_window(approved)
    }

    fn sample_window_expecting(
        &self,
        approved: &ApprovedWindow,
        expected_text: &str,
    ) -> Result<WindowObservation, UiaError> {
        self.0.sample_window_expecting(approved, expected_text)
    }

    fn fill_once(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        final_guard: &dyn Fn() -> Result<(), UiaError>,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<(), UiaError> {
        // 脚本 provider 在耗时扫描后的最终写边界调用 authorize；verify 只证明线程。
        self.0.fill_once_with_final_guard(
            approved,
            editor_identity,
            text,
            verify_thread,
            final_guard,
            with_permit,
        )
    }

    fn clear_exact(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        expected_text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        final_guard: &dyn Fn() -> Result<(), UiaError>,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<ClearTestDraftOutcome, UiaError> {
        let observation = self
            .0
            .sample_window_expecting(approved, expected_text)
            .map_err(|_| UiaError::FillNotWritten)?;
        if observation.composer.editor_identity != editor_identity
            || !observation.composer.value_is_expected
        {
            return Err(UiaError::FillNotWritten);
        }
        if !verify_thread(&observation.sample) {
            return Err(UiaError::FillNotWritten);
        }
        let mut outcome = None;
        with_permit(&mut || {
            // 最后一次 UIA 复读之后、真正清稿之前的短守卫（截止/批准/票/水位）。
            final_guard()?;
            outcome = Some(if self.0.clear_draft(expected_text) {
                ClearTestDraftOutcome::ConfirmedEmpty
            } else {
                ClearTestDraftOutcome::ClearedUnconfirmed
            });
            Ok(())
        })?;
        outcome.ok_or(UiaError::FillNotWritten)
    }
}

/// prepare/clear 共用的桌面依赖快照。
struct DesktopInventory {
    provider: Box<dyn W4DesktopProvider>,
    target: ExpectedTarget,
    index: ReadOnlyIndex,
    lineage: IndexLineage,
    #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
    hooks: Arc<TestW4Hooks>,
}

#[cfg(not(any(test, feature = "uia-e2e")))]
fn desktop_inventory(thread_a: &str) -> Option<DesktopInventory> {
    let target = build_expected_target(thread_a)?;
    let (index, lineage) = scoped_index_read();
    let provider = Box::new(RealW4Provider(WindowsUiaRealProvider::new().ok()?));
    Some(DesktopInventory {
        provider,
        target,
        index,
        lineage,
    })
}

#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
fn desktop_inventory(_: &str) -> Option<DesktopInventory> {
    // 未安装注入 → fail-closed；测试进程绝不构造真实 COM。
    let hooks = test_w4_hooks()?;
    let index = hooks.index.lock().ok()?.clone();
    Some(DesktopInventory {
        provider: Box::new(ScriptedW4Provider(Arc::clone(&hooks.provider))),
        target: hooks.expected.clone(),
        index,
        lineage: hooks.lineage.clone(),
        hooks,
    })
}

/// W4 生产读取范围 = 候选策略里的批准 A/B。
///
/// 作用域为 `Absent`/`Invalid` 时传**空名单**：所有索引行都按范围外上报，
/// 证明层 fail-closed。绝不退回全量读取——W4 打开范围外 rollout 就等于把
/// 未批准线程的历史读面暴露给候选进程。
#[cfg(not(any(test, feature = "uia-e2e")))]
fn scoped_index_read() -> (ReadOnlyIndex, IndexLineage) {
    let approved: Vec<String> = match codex_uia_scope::policy() {
        UiaScopePolicy::Active(scope) => scope.threads.to_vec(),
        UiaScopePolicy::Absent | UiaScopePolicy::Invalid(_) => Vec::new(),
    };
    let read = read_index_scoped(&approved);
    (read.index, read.lineage)
}

/// 候选服务本机验收入口显式调用，传同一服务的 router.store()。每个宿主进程一轮；
/// 不从 HTTP handler 调用。此步只起线程，不初始化 UIA、不触碰桌面。
pub(crate) fn start_local(store: Arc<ActionStore>) -> Result<(), StartError> {
    if candidate_thread_a().is_none() {
        return Err(StartError::NotCandidate);
    }
    let mut host = HOST.lock().map_err(|_| StartError::WorkerUnavailable)?;
    if host.is_some() {
        return Err(StartError::AlreadyStarted);
    }
    let (local, commands) = mpsc::channel();
    let shared = Arc::new(Shared {
        store,
        round: Mutex::new(Round::Inactive),
    });
    let worker_shared = Arc::clone(&shared);
    std::thread::Builder::new()
        .name("tuvis-uia-w4".into())
        .spawn(move || worker(worker_shared, commands))
        .map_err(|_| StartError::WorkerUnavailable)?;
    *host = Some(Coordinator { shared, local });
    Ok(())
}

/// 仅接本机明确批准的手机测试正文，保留精确字节摘要，不保存或记录正文。
pub(crate) async fn prepare_action_local(
    action_id: &str,
    approved_phone_text: &str,
) -> PrepareOutcome {
    if action_id.trim().is_empty() || approved_phone_text.trim().is_empty() {
        return PrepareOutcome::NotCalled;
    }
    let (reply, result) = oneshot::channel();
    if !send_local(LocalCommand::Prepare(
        action_id.to_owned(),
        Sha256::digest(approved_phone_text.as_bytes()).into(),
        Instant::now() + Duration::from_secs(30),
        reply,
    )) {
        return PrepareOutcome::NotCalled;
    }
    result.await.unwrap_or(PrepareOutcome::DraftUnconfirmed)
}

// 保留旧链测入口以便编译；旧入口没有明确 actionId，必须拒绝。
#[cfg(test)]
pub(crate) async fn prepare_local(_: &str) -> PrepareOutcome {
    PrepareOutcome::NotCalled
}

/// 仅由独立的本机显式操作调用。写租约争用时零调用，不排队等待锁。
pub(crate) async fn clear_local() -> ClearOutcome {
    // 本机操作本身必须晚于拒绝事件，不能提前把清理请求塞进队列等待授权。
    let authorized = active_shared().is_some_and(|shared| {
        shared
            .round
            .lock()
            .is_ok_and(|round| matches!(*round, Round::Authorized(_)))
    });
    if !authorized {
        return ClearOutcome::NotCalled;
    }
    let (reply, result) = oneshot::channel();
    if !send_local(LocalCommand::Clear(
        Instant::now() + Duration::from_secs(30),
        reply,
    )) {
        return ClearOutcome::NotCalled;
    }
    result.await.unwrap_or(ClearOutcome::OutcomeUnknown)
}

/// POST 入口对**持久 W4 用途**的分类。
///
/// 用途行由本机 prepare 在写桌面稿前落库，因此即使进程重启、内存 Round 丢失或
/// 绑定前过期，`session_send_via_uia` 仍能认出「这是 W4 验拒发动作」，只允许
/// 零写结案，绝不回落普通 UIA 发送链。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PersistedW4Purpose {
    /// 没有用途行：普通 UIA 行为完全不变。
    None,
    /// 用途行命中动作/设备/线程/正文/原票，且仍可授权 W4 验拒发。
    Active,
    /// 用途行命中，但原票当前截止或 prepare 冻结截止已过。
    Expired,
    /// 同一动作/设备/线程但正文不符。
    PayloadMismatch,
    /// 动作的设备/线程/宿主与用途冻结不符：不碰账本，按票据校验拒绝。
    ScopeMismatch,
    /// 本次请求的原票与用途冻结时绑定的原票不一致（含请求无票、旧行未绑定）：
    /// 零写拒绝，绝不让错票结案。
    TicketMismatch,
    /// T6 P1-1：旧用途行（新列 NULL，无手机 bind 的草稿元组）。保持占用、
    /// 不反推、不可再认领/走普通路由/授权 prepare/clear；既存终态仍可零写回放。
    LegacyUnbound,
}

fn digest_hex(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 持久用途读取失败：账本不可读时不能把「查询失败」当成「没有用途行」。
///
/// 三态契约：`Ok(None)` = 无用途行（普通链路不变）、`Ok(Some(_))` = 按分类处理、
/// `Err` = 用途不可判定，调用方必须零写拒绝（`uia_ledger_unavailable`），
/// **绝不**回落普通 UIA 发送链。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PurposeReadError {
    LedgerUnavailable,
}

/// 读持久用途并按本次请求分类；不写任何东西。
///
/// `ticket_digest` 为本次请求所持原票的摘要（无票为 `None`）。用途冻结时绑定
/// 的原票摘要必须存在且与它逐字一致；错票/无票/旧行（NULL）一律
/// `TicketMismatch`，绝不让同一 action 重新签发的另一张票结案。
pub(crate) fn persisted_purpose(
    store: &DeviceStore,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    payload_digest: [u8; 32],
    ticket_digest: Option<&str>,
) -> Result<PersistedW4Purpose, PurposeReadError> {
    use PersistedW4Purpose::*;
    let row = store
        .with(|conn| crate::database::dao::codex_actions::uia_w4_purpose_conn(conn, action_id))
        .map_err(|_| PurposeReadError::LedgerUnavailable)?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.device_id != device_id || row.thread_id != thread_id {
        return Ok(ScopeMismatch);
    }
    // T6 P1-1：旧行（无手机 bind 的完整草稿元组）保持占用，不可再认领/走普通
    // 路由/授权 prepare/clear；只有既存终态允许零写回放（见 POST 入口分流）。
    if !crate::database::dao::codex_actions::uia_w4_purpose_has_binding(&row) {
        return Ok(LegacyUnbound);
    }
    // 用途行冻结的原票摘要必须存在且与本次票一致（旧行 NULL = 未绑定，不能凭
    // 旧票结案；无票请求也无从证明原票身份）。
    let Some(frozen_ticket) = row.ticket_digest.as_deref().filter(|d| !d.is_empty()) else {
        return Ok(TicketMismatch);
    };
    if Some(frozen_ticket) != ticket_digest {
        return Ok(TicketMismatch);
    }
    if row.payload_digest != digest_hex(payload_digest) {
        return Ok(PayloadMismatch);
    }
    // 当前原票截止与 prepare 冻结截止取较早者：prepare 之后票被改短/封印也必须
    // 立即失效。票行缺失仍按冻结截止判断（随后登记会 fail-closed）；票表读错
    // 则用途不可判定，不能猜成「无票」。
    let ticket_expires = store
        .with(|conn| {
            crate::database::dao::codex_actions::current_uia_ticket_expires_conn(
                conn,
                action_id,
                device_id,
                thread_id,
                codex_uia_scope::HOST_ID,
            )
        })
        .map_err(|_| PurposeReadError::LedgerUnavailable)?;
    let deadline = ticket_expires
        .map(|expires| expires.min(row.expires_at))
        .unwrap_or(row.expires_at);
    if now_ms() >= deadline {
        Ok(Expired)
    } else {
        Ok(Active)
    }
}

/// 统一结案事务的 W4 包装：用途行存在时按同一事务判定结案/Active/Invalid。
/// `payload_digest` 为本次 POST 的正文摘要（GET 侧不走这里）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_purpose_terminal(
    store: &DeviceStore,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    device_name: &str,
    payload_hash: &str,
    ticket_digest: &str,
    reason: &str,
) -> Result<UiaW4Resolution, PurposeReadError> {
    let ticket = UiaTicketIdentity {
        action_id,
        digest: ticket_digest,
        device_id,
        thread_id,
        host_id: codex_uia_scope::HOST_ID,
    };
    store
        .with(|conn| {
            crate::database::dao::codex_actions::resolve_uia_w4_terminal_conn(
                conn,
                &ticket,
                Some(payload_hash),
                device_name,
                reason,
                now_ms(),
            )
        })
        .map_err(|_| PurposeReadError::LedgerUnavailable)
}

/// 进程重启后的清障：单飞锁内发现的 reserved 行只可能来自已退出进程。
/// 仅当同用途行/同票/同设备/同线程/同正文摘要时收束为 NotSent；其他情况
/// 零写返回 false（DAO 在同一事务内核对，错票/缺票不会收束）。
pub(crate) fn settle_stale_reserved(
    store: &DeviceStore,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
    ticket_digest: &str,
    reason: &str,
) -> bool {
    let ticket = UiaTicketIdentity {
        action_id,
        digest: ticket_digest,
        device_id,
        thread_id,
        host_id: codex_uia_scope::HOST_ID,
    };
    let receipt = ActionReceipt {
        action_id: action_id.to_string(),
        delivery: Delivery::NotSent,
        route: ControlRoute::DesktopUia,
        turn_id: None,
        envelope_id: None,
        reason_code: Some(reason.to_string()),
    };
    store
        .with(|conn| {
            crate::database::dao::codex_actions::settle_stale_uia_w4_reserved_conn(
                conn,
                &ticket,
                &receipt,
                now_ms(),
            )
        })
        .unwrap_or(false)
}

/// 原票当前是否仍可授权（已 registered 的票按原 expires_at 继续约束）。
pub(crate) fn ticket_still_current(
    store: &DeviceStore,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
) -> bool {
    store
        .with(|conn| {
            crate::database::dao::codex_actions::current_uia_ticket_expires_conn(
                conn,
                action_id,
                device_id,
                thread_id,
                codex_uia_scope::HOST_ID,
            )
        })
        .ok()
        .flatten()
        .is_some_and(|expires| now_ms() < expires)
}

/// prepare 读取手机 `bind` 已持久化的完整冻结元组；没有绑定 → `None`（prepare
/// 必须 `NotCalled`，绝不代手机补造用途行）。
struct BoundPurpose {
    ticket_digest: String,
    draft_generation: String,
    draft_revision: i64,
    purpose_revision: i64,
    payload_digest: String,
    expires_at: i64,
}

fn read_bound_purpose(
    store: &ActionStore,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
) -> Option<BoundPurpose> {
    let row = store
        .device_store()
        .with(|conn| crate::database::dao::codex_actions::uia_w4_purpose_conn(conn, action_id))
        .ok()
        .flatten()?;
    if row.device_id != device_id
        || row.thread_id != thread_id
        || row.host_id != codex_uia_scope::HOST_ID
        || !crate::database::dao::codex_actions::uia_w4_purpose_has_binding(&row)
    {
        return None;
    }
    Some(BoundPurpose {
        ticket_digest: row.ticket_digest.filter(|digest| !digest.is_empty())?,
        draft_generation: row
            .draft_generation
            .filter(|generation| !generation.is_empty())?,
        draft_revision: row.draft_revision?,
        purpose_revision: row.purpose_revision?,
        payload_digest: row.payload_digest,
        expires_at: row.expires_at,
    })
}

/// 按明确动作标识读取仍开放、未过期且尚未登记动作的原票（摘要 + 截止）。
fn open_ticket_row(
    store: &ActionStore,
    action_id: &str,
    device_id: &str,
    thread_id: &str,
) -> Option<(String, i64)> {
    store.device_store().with(|conn| {
        conn.query_row(
            "SELECT digest, expires_at FROM codex_uia_action_ticket t \
             WHERE t.action_id=?1 AND t.device_id=?2 AND t.thread_id=?3 AND t.host_id=?4 \
             AND t.route='desktop_uia' AND t.disposition IS NULL AND t.expires_at>?5 \
             AND NOT EXISTS(SELECT 1 FROM codex_actions a WHERE a.action_id=t.action_id)",
            rusqlite::params![
                action_id,
                device_id,
                thread_id,
                codex_uia_scope::HOST_ID,
                now_ms()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()
    })
}

/// 已绑定 POST 的**只读验拒发**（由 `session_send_via_uia` 在真实新登记 POST
/// 拿到 BoundPost 后、任何普通发送链之前调用）。
///
/// 只做一次前台检查 + 一次只读采样/线程证明：不导航、不置前、不填、不清、
/// 不提交，也不持有写许可。取不到协调器应答（超时/worker 已退出）按 `Unknown`
/// 并让本轮失效，绝不回落到普通发送链。
pub(crate) fn verify_bound_post(
    action_id: &str,
    thread_id: &str,
    payload_digest: [u8; 32],
) -> W4BoundPostVerdict {
    let (reply, result) = mpsc::sync_channel(1);
    if !send_local(LocalCommand::VerifyBoundPost {
        action_id: action_id.to_owned(),
        thread_id: thread_id.to_owned(),
        payload_digest,
        reply,
    }) {
        // worker 已退出/通道断开：绑定事实不再可确认，让本轮失效（不授权清理）。
        if let Some(shared) = active_shared() {
            retire_bound_post(&shared, action_id, payload_digest, false);
        }
        return W4BoundPostVerdict::BindingLost;
    }
    match result.recv_timeout(Duration::from_secs(5)) {
        Ok(verdict) => verdict,
        Err(_) => {
            if let Some(shared) = active_shared() {
                retire_bound_post(&shared, action_id, payload_digest, false);
            }
            W4BoundPostVerdict::Unknown
        }
    }
}

fn send_local(command: LocalCommand) -> bool {
    HOST.lock()
        .ok()
        .and_then(|host| host.as_ref().map(|host| host.local.send(command).is_ok()))
        .unwrap_or(false)
}

fn active_shared() -> Option<Arc<Shared>> {
    Some(Arc::clone(&HOST.lock().ok()?.as_ref()?.shared))
}

pub(crate) fn status_local() -> serde_json::Value {
    let Some(shared) = active_shared() else {
        return serde_json::json!({"state":"inactive"});
    };
    let Ok(round) = shared.round.lock() else {
        return serde_json::json!({"state":"inactive"});
    };
    match &*round {
        Round::Inactive => serde_json::json!({"state":"inactive"}),
        Round::Expired => serde_json::json!({"state":"expired"}),
        Round::AwaitingPost(approval) if approval.expired() => {
            serde_json::json!({"state":"expired"})
        }
        Round::AwaitingPost(approval) => {
            let wall = approval.expires_at.saturating_sub(now_ms()).max(0) as u64;
            let mono = approval
                .deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64;
            serde_json::json!({"state":"awaitingPost", "remainingMs":wall.min(mono)})
        }
        Round::BoundPost(_) => serde_json::json!({"state":"processing"}),
        Round::Authorized(_) => serde_json::json!({"state":"authorized"}),
    }
}

/// 真实 POST 获得同一写租约、核销服务端票据且新行 Reserved 后、真实编排前调用。
/// 只绑定本机准备时选定的原 actionId、设备、线程与正文摘要。非 W4 的 POST 照常处理。
pub(crate) fn bind_registered_post(
    lease: &OwnedMutexGuard<()>,
    device_id: &str,
    action_id: &str,
    thread_id: &str,
    original_phone_payload_sha256: [u8; 32],
) -> bool {
    if !Arc::ptr_eq(OwnedMutexGuard::mutex(lease), uia_host_single_flight()) {
        return false;
    }
    let Some(shared) = active_shared() else {
        return false;
    };
    let Ok(mut round) = shared.round.lock() else {
        return false;
    };
    let Round::AwaitingPost(approval) = &*round else {
        return false;
    };
    if approval.expired()
        || !approval.is_current(&shared.store)
        || approval.device_id != device_id
        || approval.thread_a != thread_id
        || approval.frozen_action_id != action_id
        || approval.phone_digest != original_phone_payload_sha256
        || !matches_action(&shared, approval, action_id, ActionState::Reserved)
    {
        return false;
    }
    if let Round::AwaitingPost(approval) = std::mem::replace(&mut *round, Round::Inactive) {
        *round = Round::BoundPost(Action {
            approval,
            id: action_id.to_owned(),
        });
        true
    } else {
        false
    }
}

/// T6 P1-1：手机 `verify_refusal`（不带明文正文）在单飞锁内把本机
/// `AwaitingPost` 轮次绑定为 `BoundPost`。
///
/// 与 [`bind_registered_post`] 不同，本入口**不要求**服务端动作行已登记
/// `Reserved`：verify_refusal 只验拒、不建发送动作行；终态 NotSent 由
/// `settle_uia_w4_purpose_refusal_conn` 在同一 CAS 事务内持久。调用方必须已核对
/// 手机用途元组（代际/修订/用途修订/正文摘要/原票）。
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind_purpose_post(
    lease: &OwnedMutexGuard<()>,
    device_id: &str,
    action_id: &str,
    thread_id: &str,
    original_phone_payload_sha256: [u8; 32],
    purpose_revision: i64,
    draft_generation: &str,
    draft_revision: i64,
) -> bool {
    if !Arc::ptr_eq(OwnedMutexGuard::mutex(lease), uia_host_single_flight()) {
        return false;
    }
    let Some(shared) = active_shared() else {
        return false;
    };
    let Ok(mut round) = shared.round.lock() else {
        return false;
    };
    let Round::AwaitingPost(approval) = &*round else {
        return false;
    };
    if approval.expired()
        || !approval.is_current(&shared.store)
        || approval.device_id != device_id
        || approval.thread_a != thread_id
        || approval.frozen_action_id != action_id
        || approval.phone_digest != original_phone_payload_sha256
        || approval.purpose_revision != purpose_revision
        || approval.draft_generation != draft_generation
        || approval.draft_revision != draft_revision
        || !purpose_tuple_matches(&shared, approval, action_id)
    {
        return false;
    }
    let Round::AwaitingPost(approval) = std::mem::replace(&mut *round, Round::Inactive) else {
        return false;
    };
    *round = Round::BoundPost(Action {
        approval,
        id: action_id.to_owned(),
    });
    true
}

/// T6 P1-1：`/m/api/v1/session-send` 的 **W4 用途分支**（显式互斥于普通发送）。
///
/// * `bind`：只登记原票/草稿元数据，不建发送动作行、不核销原票；
/// * `verify_refusal`：只验拒。仅当本轮精确临时稿在场（本机 prepare 后
///   `AwaitingPost`）才允许持久 `uia_draft_present`；未准备/失效/证据不足只报
///   真实结论，绝不冒充“已有稿”。全程零置前/导航/填/清/Invoke。
///
/// 分流权威是 body 的 `w4Purpose.op`；URL query 只是手机侧标记，不参与授权。
/// 所有响应 `Cache-Control: no-store`。
pub(crate) async fn session_send_w4_purpose(
    st: &Arc<crate::remote::server::RemoteState>,
    device_id: &str,
    device_name: &str,
    req: &crate::remote::api::SessionSendReq,
) -> axum::response::Response {
    use crate::database::dao::codex_actions as dao;

    let sid = req.session_id.trim().to_owned();
    if sid.is_empty() {
        return crate::remote::api::bad_request();
    }
    // 用途分支只登记/校验元数据：任何明文正文（含附件标记行）都不是合法请求，
    // 也不允许借队列标志/实例 ID 越队或改派。
    if !req.text.is_empty()
        || req.instance_id.is_some()
        || req.queue_only == Some(true)
        || req.bypass_paused_queue == Some(true)
    {
        return w4_purpose_error(StatusCode::BAD_REQUEST, "w4_purpose_invalid");
    }
    if req.codex_route.as_deref() != Some("desktop_uia") {
        return w4_purpose_error(StatusCode::CONFLICT, "codex_send_route_changed");
    }
    let Some(action_id) = req
        .action_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return crate::remote::api::bad_request();
    };
    let Some(action_ticket) = req
        .action_ticket
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return crate::remote::api::bad_request();
    };
    // 三态已由 `api::session_send` 早分流：本函数只在「字段存在且非 null」时被
    // 调用。`given()` 仍做一次纵深防御（缺失/显式 null 一律 400，不猜）。
    let Some(meta_value) = req.w4_purpose.given() else {
        return w4_purpose_error(StatusCode::BAD_REQUEST, "w4_purpose_invalid");
    };
    let meta = match parse_w4_purpose(meta_value) {
        Ok(meta) => meta,
        Err(code) => return w4_purpose_error(StatusCode::BAD_REQUEST, code),
    };
    // 线程必须就是本次会话；宿主只认本机候选固定值，路由/原票由票据表逐项复核。
    if meta.thread_id != sid || meta.host_id != codex_uia_scope::HOST_ID {
        return w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_invalid");
    }
    if !candidate_enabled() {
        return w4_purpose_error(StatusCode::CONFLICT, "uia_candidate_disabled");
    }
    // W4 只沿用已签 desktop_uia 票、已批准设备和目标 A（无论 A-only 开关是否
    // 显式开启，本机 prepare 的协调器也只服务 policy.threads[0]）。
    if candidate_thread_a().as_deref() != Some(sid.as_str()) {
        return w4_purpose_error(StatusCode::FORBIDDEN, "uia_a_only_target_not_current");
    }
    // A-only / 批准目标 / 本机批准设备：任何一项不成立都不得登记用途或核销原票。
    if let Some(code) = codex_uia_scope::a_only_target_refusal(&sid) {
        return w4_purpose_error(StatusCode::FORBIDDEN, code);
    }
    if let Some(code) = codex_uia_scope::qualification_refusal(&sid) {
        return w4_purpose_error(StatusCode::FORBIDDEN, code);
    }
    if codex_uia_scope::approved_device().as_deref() != Some(device_id) {
        return w4_purpose_error(StatusCode::FORBIDDEN, "uia_device_unapproved");
    }
    let now = now_ms();
    if !st
        .store
        .with(|conn| crate::remote::pairing::device_valid(conn, device_id, now))
    {
        return w4_purpose_error(StatusCode::FORBIDDEN, "uia_device_unapproved");
    }
    let ticket_digest = codex_uia_scope::ticket_digest(action_ticket);

    if meta.op == W4PurposeOp::Bind {
        let Some(expires_at) = meta.expires_at else {
            return w4_purpose_error(StatusCode::BAD_REQUEST, "w4_purpose_invalid");
        };
        return match st.store.with(|conn| {
            dao::bind_uia_w4_purpose_conn(
                conn,
                action_id,
                device_id,
                &sid,
                &meta.host_id,
                &ticket_digest,
                &meta.draft_generation,
                meta.draft_revision,
                &meta.payload_digest,
                expires_at,
                now,
            )
        }) {
            Ok(dao::UiaW4BindOutcome::Bound(revision))
            | Ok(dao::UiaW4BindOutcome::Idempotent(revision)) => {
                let mut reply = serde_json::json!({
                    "status": "w4_purpose_bound",
                    "purposeRevision": revision,
                });
                // 原样回显手机侧请求标识（只用于手机确认回执归属；服务端不解释）。
                if let Some(request_id) = meta.bind_request_id.as_deref() {
                    reply["bindRequestId"] = serde_json::Value::String(request_id.to_string());
                }
                crate::remote::api::json_no_store(StatusCode::OK, reply)
            }
            // 不同元组 / 普通登记抢先 / 旧行占用：零写冲突。
            Ok(dao::UiaW4BindOutcome::Conflict) => {
                w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_conflict")
            }
            Ok(dao::UiaW4BindOutcome::TicketInvalid) => {
                w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_ticket_invalid")
            }
            Err(_) => w4_purpose_error(StatusCode::SERVICE_UNAVAILABLE, "uia_ledger_unavailable"),
        };
    }

    verify_w4_refusal(
        st,
        device_id,
        device_name,
        &sid,
        action_id,
        &ticket_digest,
        &meta,
    )
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum W4PurposeOp {
    Bind,
    VerifyRefusal,
}

struct W4PurposeMeta {
    op: W4PurposeOp,
    host_id: String,
    thread_id: String,
    draft_generation: String,
    draft_revision: i64,
    payload_digest: String,
    expires_at: Option<i64>,
    /// 手机侧 bind 请求标识：服务端**不识语义**，仅在 bind 回执原样回显
    /// （手机据此确认「这条回执属于我这一发」）。不持久化、不参与匹配。
    bind_request_id: Option<String>,
}

/// 严格解析 `w4Purpose`：未知子操作/错类型/未知字段一律拒绝，不做宽容猜测。
fn parse_w4_purpose(value: &serde_json::Value) -> Result<W4PurposeMeta, &'static str> {
    let object = value.as_object().ok_or("w4_purpose_invalid")?;
    const KEYS: [&str; 8] = [
        "op",
        "hostId",
        "threadId",
        "draftGeneration",
        "draftRevision",
        "payloadDigest",
        "expiresAt",
        "bindRequestId",
    ];
    if object.keys().any(|key| !KEYS.contains(&key.as_str())) {
        return Err("w4_purpose_invalid");
    }
    let op = match object.get("op").and_then(serde_json::Value::as_str) {
        Some("bind") => W4PurposeOp::Bind,
        Some("verify_refusal") => W4PurposeOp::VerifyRefusal,
        _ => return Err("w4_purpose_unknown_op"),
    };
    let string_field = |name: &str| -> Result<String, &'static str> {
        object
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| {
                !text.is_empty() && text.len() <= 256 && !text.chars().any(|ch| ch.is_control())
            })
            .map(str::to_owned)
            .ok_or("w4_purpose_invalid")
    };
    let host_id = string_field("hostId")?;
    let thread_id = string_field("threadId")?;
    let draft_generation = string_field("draftGeneration")?;
    let draft_revision = object
        .get("draftRevision")
        .and_then(serde_json::Value::as_i64)
        .filter(|revision| *revision >= 0)
        .ok_or("w4_purpose_invalid")?;
    let payload_digest = object
        .get("payloadDigest")
        .and_then(serde_json::Value::as_str)
        .filter(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        })
        .map(str::to_owned)
        .ok_or("w4_purpose_invalid")?;
    let expires_at = match object.get("expiresAt") {
        None => None,
        Some(value) => Some(
            value
                .as_i64()
                .filter(|expires| *expires > 0)
                .ok_or("w4_purpose_invalid")?,
        ),
    };
    if op == W4PurposeOp::Bind && expires_at.is_none() {
        return Err("w4_purpose_invalid");
    }
    // 该键只属于 bind（回执归属回显）；verify_refusal 不接受它（严格白名单
    // 不因一个回显字段放宽）。
    if op == W4PurposeOp::VerifyRefusal && object.contains_key("bindRequestId") {
        return Err("w4_purpose_invalid");
    }
    let bind_request_id = match object.get("bindRequestId") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .map(str::trim)
                .filter(|text| {
                    !text.is_empty() && text.len() <= 256 && !text.chars().any(|ch| ch.is_control())
                })
                .map(str::to_owned)
                .ok_or("w4_purpose_invalid")?,
        ),
    };
    Ok(W4PurposeMeta {
        op,
        host_id,
        thread_id,
        draft_generation,
        draft_revision,
        payload_digest,
        expires_at,
        bind_request_id,
    })
}

fn w4_purpose_error(status: StatusCode, code: &'static str) -> axum::response::Response {
    crate::remote::api::json_no_store(
        status,
        serde_json::json!({"error": code, "reasonCode": code}),
    )
}

fn hex_to_sha256(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (index, chunk) in hex.as_bytes().chunks_exact(2).enumerate() {
        let pair = std::str::from_utf8(chunk).ok()?;
        bytes[index] = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(bytes)
}

/// 只读回放：动作行 + 用途行 + 原票摘要/正文摘要/设备/线程全部匹配才投影。
/// 不做任何写入（不结案、不核销、不推进阶段）。
fn w4_purpose_projection(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    thread_id: &str,
    action_id: &str,
    ticket_digest: &str,
    payload_digest: &str,
) -> Result<Option<serde_json::Value>, ()> {
    use crate::database::dao::codex_actions as dao;
    use crate::services::codex_desktop_ipc::types::ControlRoute;
    st.store
        .with(|conn| -> rusqlite::Result<Option<serde_json::Value>> {
            let Some(purpose) = dao::uia_w4_purpose_conn(conn, action_id)? else {
                return Ok(None);
            };
            if purpose.device_id != device_id
                || purpose.thread_id != thread_id
                || purpose.host_id != codex_uia_scope::HOST_ID
                || !dao::uia_w4_purpose_has_binding(&purpose)
                || purpose.ticket_digest.as_deref() != Some(ticket_digest)
                || purpose.payload_digest != payload_digest
            {
                return Ok(None);
            }
            let Some(row) = dao::get_row(conn, action_id)? else {
                return Ok(None);
            };
            if row.device_id != device_id
                || row.thread_id != thread_id
                || row.kind != "send"
                || row.route != ControlRoute::DesktopUia
                || row.payload_hash != payload_digest
            {
                return Ok(None);
            }
            super::super::codex_ipc::uia_action_projection(conn, &row).map(Some)
        })
        .map_err(|_| ())
}

fn replay_w4_purpose_projection(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    thread_id: &str,
    action_id: &str,
    ticket_digest: &str,
    payload_digest: &str,
) -> Option<axum::response::Response> {
    match w4_purpose_projection(
        st,
        device_id,
        thread_id,
        action_id,
        ticket_digest,
        payload_digest,
    ) {
        Ok(Some(body)) => Some(crate::remote::api::json_no_store(StatusCode::OK, body)),
        Ok(None) => None,
        Err(()) => Some(crate::remote::api::json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "status":"desktop_uia_maybe_submitted", "route":"desktop_uia",
                "actionId":action_id, "reasonCode":"uia_ledger_unavailable",
                "draftMayBeKept":true, "needsDesktopConfirmation":true,
            }),
        )),
    }
}

/// `verify_refusal` 主体：只验拒、不新建发送动作行；精确临时稿在场才持久
/// `uia_draft_present`，随后才授权本机清一次。
async fn verify_w4_refusal(
    st: &Arc<crate::remote::server::RemoteState>,
    device_id: &str,
    device_name: &str,
    thread_id: &str,
    action_id: &str,
    ticket_digest: &str,
    meta: &W4PurposeMeta,
) -> axum::response::Response {
    use crate::database::dao::codex_actions as dao;

    // 用途行必须已由 bind 完整登记，且本次请求元组逐项一致；缺行/旧行/错 revision
    // /错代际/错摘要/错票一律零写拒绝（不泄露差异）。
    let row = match st
        .store
        .with(|conn| dao::uia_w4_purpose_conn(conn, action_id))
    {
        Ok(Some(row)) => row,
        Ok(None) => return w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_unbound"),
        Err(_) => {
            return w4_purpose_error(StatusCode::SERVICE_UNAVAILABLE, "uia_ledger_unavailable")
        }
    };
    // 期限以 bind 行冻结值为准：手机 verify 请求本就不携带 `expiresAt`；即使
    // 携带也不参与匹配（只作诊断），真正截止由下方 deadline 与结案事务判定。
    let tuple_matches = row.device_id == device_id
        && row.thread_id == thread_id
        && row.host_id == meta.host_id
        && dao::uia_w4_purpose_has_binding(&row)
        && row.ticket_digest.as_deref() == Some(ticket_digest)
        && row.draft_generation.as_deref() == Some(meta.draft_generation.as_str())
        && row.draft_revision == Some(meta.draft_revision)
        && row.payload_digest == meta.payload_digest;
    if !tuple_matches {
        return w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_invalid");
    }

    // 已到截止：按既有统一结案事务持久 NotSent（不回落普通链），再只读回放。
    let now = now_ms();
    let ticket_expires = st.store.with(|conn| {
        dao::current_uia_ticket_expires_conn(
            conn,
            action_id,
            device_id,
            thread_id,
            codex_uia_scope::HOST_ID,
        )
    });
    let deadline = match ticket_expires {
        Ok(Some(expires)) => expires.min(row.expires_at),
        Ok(None) => row.expires_at,
        Err(_) => {
            return w4_purpose_error(StatusCode::SERVICE_UNAVAILABLE, "uia_ledger_unavailable")
        }
    };
    if now >= deadline {
        let resolution = resolve_purpose_terminal(
            &st.store,
            action_id,
            device_id,
            thread_id,
            device_name,
            &row.payload_digest,
            ticket_digest,
            "uia_prepare_expired",
        );
        return match resolution {
            Ok(resolution) if resolution.settled() => replay_w4_purpose_projection(
                st,
                device_id,
                thread_id,
                action_id,
                ticket_digest,
                &row.payload_digest,
            )
            .unwrap_or_else(|| {
                uia_unsettled_response(
                    action_id,
                    "desktop_uia_maybe_submitted",
                    "uia_ledger_unavailable",
                )
            }),
            Ok(_) => w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_conflict"),
            Err(_) => {
                uia_unsettled_response(action_id, "desktop_uia_inflight", "uia_ledger_unavailable")
            }
        };
    }

    // 已有动作行：同身份终态直接只读回放；崩溃遗留的 reserved 只允许按持久用途
    // 收束为 NotSent（既有语义）；其他身份/状态零写冲突。
    let existing = st.store.with(|conn| dao::get_row(conn, action_id));
    match existing {
        Ok(Some(action)) => {
            let same_identity = action.device_id == device_id
                && action.thread_id == thread_id
                && action.kind == "send"
                && action.route == ControlRoute::DesktopUia
                && action.payload_hash == row.payload_digest;
            if !same_identity {
                return w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_conflict");
            }
            if action.state == ActionState::Reserved {
                let ticket = UiaTicketIdentity {
                    action_id,
                    digest: ticket_digest,
                    device_id,
                    thread_id,
                    host_id: codex_uia_scope::HOST_ID,
                };
                let receipt = ActionReceipt {
                    action_id: action_id.to_string(),
                    delivery: Delivery::NotSent,
                    route: ControlRoute::DesktopUia,
                    turn_id: None,
                    envelope_id: None,
                    reason_code: Some("uia_binding_lost".to_string()),
                };
                match st.store.with(|conn| {
                    dao::settle_stale_uia_w4_reserved_conn(conn, &ticket, &receipt, now_ms())
                }) {
                    Ok(true) => {}
                    Ok(false) => {
                        return w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_conflict")
                    }
                    Err(_) => {
                        return uia_unsettled_response(
                            action_id,
                            "desktop_uia_maybe_submitted",
                            "uia_ledger_unavailable",
                        )
                    }
                }
            }
            return replay_w4_purpose_projection(
                st,
                device_id,
                thread_id,
                action_id,
                ticket_digest,
                &row.payload_digest,
            )
            .unwrap_or_else(|| {
                uia_unsettled_response(
                    action_id,
                    "desktop_uia_maybe_submitted",
                    "uia_ledger_unavailable",
                )
            });
        }
        Ok(None) => {}
        Err(_) => {
            return uia_unsettled_response(
                action_id,
                "desktop_uia_maybe_submitted",
                "uia_ledger_unavailable",
            )
        }
    }

    let Ok(single_flight) = uia_host_single_flight().clone().try_lock_owned() else {
        // 占锁失败：只读回放既有事实；没有可回放行则保持“处理中”，不冒充拒绝。
        return replay_w4_purpose_projection(
            st,
            device_id,
            thread_id,
            action_id,
            ticket_digest,
            &row.payload_digest,
        )
        .unwrap_or_else(|| {
            uia_unsettled_response(action_id, "desktop_uia_in_progress", "uia_session_busy")
        });
    };
    // 锁内重读用途行，防止 bind 之后被并发改写（新列只允许首绑，实际不会）；
    // 更关键的是与 prepare/其它 POST 共用同一单飞租约。
    let Some(row) = st
        .store
        .with(|conn| dao::uia_w4_purpose_conn(conn, action_id))
        .ok()
        .flatten()
    else {
        return w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_invalid");
    };
    if row.ticket_digest.as_deref() != Some(ticket_digest)
        || row.draft_generation.as_deref() != Some(meta.draft_generation.as_str())
        || row.draft_revision != Some(meta.draft_revision)
        || row.payload_digest != meta.payload_digest
        || !dao::uia_w4_purpose_has_binding(&row)
    {
        return w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_invalid");
    }
    let Some(payload_digest) = hex_to_sha256(&row.payload_digest) else {
        return w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_invalid");
    };

    // 只读验拒发：前台检查 + 单次采样/线程证明；不导航/不置前/不填/不清/不提交。
    // 未处于本机 prepare 的 AwaitingPost（未准备/重启/已被替换）→ BindingLost，
    // 绝不把“未见稿”冒充成“已有稿”。采样是阻塞口，挪到 blocking 线程并继续持有
    // 同一单飞租约（与既有 W4 POST 分支同纪律）。
    let verdict = {
        let action_owned = action_id.to_string();
        let thread_owned = thread_id.to_string();
        let device_owned = device_id.to_string();
        let generation = row.draft_generation.clone().unwrap_or_default();
        let purpose_revision = row.purpose_revision.unwrap_or_default();
        let draft_revision = row.draft_revision.unwrap_or_default();
        match tokio::task::spawn_blocking(move || {
            let bound = bind_purpose_post(
                &single_flight,
                &device_owned,
                &action_owned,
                &thread_owned,
                payload_digest,
                purpose_revision,
                &generation,
                draft_revision,
            );
            if bound {
                verify_bound_post(&action_owned, &thread_owned, payload_digest)
            } else {
                W4BoundPostVerdict::BindingLost
            }
        })
        .await
        {
            Ok(verdict) => verdict,
            Err(_) => W4BoundPostVerdict::Unknown,
        }
    };
    // T6 P1-1：verify_refusal **只**在本轮精确临时稿确实在场时持久拒绝
    // `uia_draft_present`。未准备/失效/证据不足绝不冒充已有稿，也不写任何终态
    // （保留原动作核对与锚），只回既有 UIA 状态投影。
    if verdict != W4BoundPostVerdict::DraftPresent {
        let reason = match verdict {
            W4BoundPostVerdict::DraftMissing => "uia_draft_missing",
            W4BoundPostVerdict::DraftExpired => "uia_prepare_expired",
            W4BoundPostVerdict::Unknown => "uia_post_unverified",
            W4BoundPostVerdict::BindingLost | W4BoundPostVerdict::DraftPresent => {
                "uia_binding_lost"
            }
        };
        return crate::remote::api::json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "actionId": action_id,
                "route": "desktop_uia",
                "status": "desktop_uia_in_progress",
                "state": "reserved",
                "reasonCode": reason,
                "receipt": null,
                "position": null,
                "draftMayBeKept": true,
                "needsDesktopConfirmation": false,
            }),
        );
    }
    let reason = "uia_draft_present";
    let ticket = UiaTicketIdentity {
        action_id,
        digest: ticket_digest,
        device_id,
        thread_id,
        host_id: codex_uia_scope::HOST_ID,
    };
    match st.store.with(|conn| {
        dao::settle_uia_w4_purpose_refusal_conn(
            conn,
            &ticket,
            &row.payload_digest,
            device_name,
            reason,
            now_ms(),
        )
    }) {
        Ok(resolution) if resolution.settled() => {
            if verdict == W4BoundPostVerdict::DraftPresent {
                // 持久拒绝读回成立才授权本机清一次；手机无权触发清理。
                record_persisted_draft_refusal(action_id, thread_id, payload_digest);
            }
            replay_w4_purpose_projection(
                st,
                device_id,
                thread_id,
                action_id,
                ticket_digest,
                &row.payload_digest,
            )
            .unwrap_or_else(|| {
                uia_unsettled_response(
                    action_id,
                    "desktop_uia_maybe_submitted",
                    "uia_ledger_unavailable",
                )
            })
        }
        // 事务不确认结案（身份/正文/票不符或竞态）：零写拒绝。
        Ok(_) => w4_purpose_error(StatusCode::CONFLICT, "w4_purpose_conflict"),
        Err(_) => uia_unsettled_response(
            action_id,
            "desktop_uia_maybe_submitted",
            "uia_ledger_unavailable",
        ),
    }
}

/// 只由真实新 POST 在其租约内发出。发送者须已证实原动作停在 Registered、
/// DraftPresent + NotTouched、零置前/导航/填稿/Invoke，并已读回持久拒绝。
/// GET、重放、预拒绝和整段替换 runner 不接此钩子。本钩子只登记证据，不执行清理。
pub(crate) fn record_persisted_draft_refusal(
    action_id: &str,
    thread_id: &str,
    original_phone_payload_sha256: [u8; 32],
) {
    let Some(shared) = active_shared() else {
        return;
    };
    let Ok(mut round) = shared.round.lock() else {
        return;
    };
    let Round::BoundPost(action) = &*round else {
        return;
    };
    if action.id != action_id
        || action.approval.thread_a != thread_id
        || action.approval.phone_digest != original_phone_payload_sha256
    {
        return;
    }
    let authorized = action.approval.is_current(&shared.store)
        && matches_action(&shared, &action.approval, &action.id, ActionState::Rejected);
    let matched = std::mem::replace(&mut *round, Round::Inactive);
    if authorized {
        if let Round::BoundPost(action) = matched {
            *round = Round::Authorized(action);
        }
    }
}

fn candidate_thread_a() -> Option<String> {
    if !candidate_enabled() {
        return None;
    }
    match codex_uia_scope::policy() {
        UiaScopePolicy::Active(scope) => Some(scope.threads[0].clone()),
        _ => None,
    }
}

impl Approval {
    fn expired(&self) -> bool {
        now_ms() >= self.expires_at || Instant::now() >= self.deadline
    }

    fn is_current(&self, store: &ActionStore) -> bool {
        self.is_current_in_scope(
            store,
            candidate_thread_a().as_deref(),
            codex_uia_scope::approved_device().as_deref(),
        )
    }

    fn is_current_in_scope(
        &self,
        store: &ActionStore,
        thread_a: Option<&str>,
        device_id: Option<&str>,
    ) -> bool {
        thread_a == Some(self.thread_a.as_str())
            && device_id == Some(self.device_id.as_str())
            && store.device_valid(&self.device_id)
    }
}

/// T6 P1-1：本轮冻结的完整用途元组（用途修订/草稿代际/代内修订/原票摘要/
/// 正文摘要）必须仍与持久行逐项一致。绑定后手机无权改写；旧行/换票/改稿都不符。
fn purpose_tuple_matches(shared: &Shared, approval: &Approval, id: &str) -> bool {
    read_bound_purpose(&shared.store, id, &approval.device_id, &approval.thread_a).is_some_and(
        |bound| {
            bound.purpose_revision == approval.purpose_revision
                && bound.draft_generation == approval.draft_generation
                && bound.draft_revision == approval.draft_revision
                && bound.ticket_digest == approval.ticket_digest
                && bound.payload_digest == digest_hex(approval.phone_digest)
        },
    )
}

fn matches_action(shared: &Shared, approval: &Approval, id: &str, state: ActionState) -> bool {
    if !purpose_tuple_matches(shared, approval, id) {
        return false;
    }
    let Some((device, thread, digest, snapshot)) = shared.store.action_identity(id) else {
        return false;
    };
    let approved_digest: String = approval
        .phone_digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if device != approval.device_id
        || thread != approval.thread_a
        || digest != approved_digest
        || snapshot.kind != "send"
        || snapshot.route != ControlRoute::DesktopUia
        || snapshot.state != state
        || shared.store.uia_phase(id).ok().flatten().as_deref() != Some("registered")
    {
        return false;
    }
    match state {
        ActionState::Reserved => snapshot.receipt.is_none(),
        ActionState::Rejected => snapshot.receipt.is_some_and(|receipt| {
            receipt.action_id == id
                && receipt.route == ControlRoute::DesktopUia
                && receipt.delivery == Delivery::NotSent
                && receipt.reason_code.as_deref() == Some("uia_draft_present")
                && receipt.turn_id.is_none()
                && receipt.envelope_id.is_none()
        }),
        _ => false,
    }
}

/// 非 Send 的 provider、原根、Document、编辑器和精确测试稿始终只在此线程。
struct PreparedDraft {
    provider: Box<dyn W4DesktopProvider>,
    target: ExpectedTarget,
    window: ApprovedWindow,
    editor_identity: String,
    text: String,
    /// prepare 时同次读取的只读索引；验拒发只与它比对，不重新扫描历史。
    index: ReadOnlyIndex,
    lineage: IndexLineage,
    #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
    hooks: Arc<TestW4Hooks>,
}

fn worker(shared: Arc<Shared>, commands: mpsc::Receiver<LocalCommand>) {
    let mut draft = None;
    let mut prepared_once = false;
    loop {
        if let Ok(mut round) = shared.round.lock() {
            if matches!(&*round, Round::AwaitingPost(approval) if approval.expired()) {
                *round = Round::Expired;
                draft = None;
                prepared_once = false;
            }
        }
        let command = match commands.recv_timeout(Duration::from_millis(200)) {
            Ok(command) => command,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match command {
            LocalCommand::Prepare(action_id, digest, deadline, reply) => {
                let outcome = prepare(
                    &shared,
                    &mut prepared_once,
                    &mut draft,
                    action_id,
                    digest,
                    deadline,
                );
                let _ = reply.send(outcome);
            }
            LocalCommand::Clear(deadline, reply) => {
                let outcome = clear(&shared, &mut draft, deadline);
                let _ = reply.send(outcome);
            }
            LocalCommand::VerifyBoundPost {
                action_id,
                thread_id,
                payload_digest,
                reply,
            } => {
                let verdict = verify_bound_post_inner(
                    &shared,
                    draft.as_ref(),
                    &action_id,
                    &thread_id,
                    payload_digest,
                );
                let _ = reply.send(verdict);
            }
        }
    }
}

#[cfg(not(any(test, feature = "uia-e2e")))]
fn is_idle(store: &ActionStore, thread_id: &str) -> bool {
    let key = ThreadKey {
        host_id: codex_uia_scope::HOST_ID.into(),
        thread_id: thread_id.to_owned(),
    };
    latest_turn_running(thread_id) == Some(false)
        && matches!(store.thread_has_pending_work(&key), Ok(false))
}

/// W4 本地证明必须带正式水位：没有 `formal_watermark` 的绑定不构成可提交证据。
fn prove_with_lineage(
    target: &ExpectedTarget,
    window: &ApprovedWindow,
    sample: &WindowSample,
    index: &ReadOnlyIndex,
    lineage: &IndexLineage,
) -> bool {
    matches!(
        prove_target_with_lineage(target, window, sample, index, lineage),
        ProofOutcome::Verified(binding) if binding.formal_watermark.is_some()
    )
}

/// prepare 冻结的 A/B 正式水位必须与当前读取的同身份水位逐字段一致。
///
/// 清稿前用它复核“窗口证据仍属于 prepare 时的同一段正式历史”；任一水位缺失、
/// 不完整、换代或增长都不得授权清理（保稿、零 clear）。
fn lineage_matches(frozen: &IndexLineage, current: &IndexLineage, thread: &str) -> bool {
    let Some(side) = codex_uia_scope::side_line_for(thread) else {
        return false;
    };
    [thread, side.as_str()]
        .iter()
        .all(|id| match (frozen.get(id), current.get(id)) {
            (Some(frozen), Some(current)) => {
                frozen.watermark.is_complete() && frozen.watermark == current.watermark
            }
            _ => false,
        })
}

/// 让已绑定但不再可确认的 POST 失效：正常失效回 `Inactive`，过期回 `Expired`。
/// 只有仍是**同一动作/同一正文摘要**的 BoundPost 才被改写，不覆盖新状态。
fn retire_bound_post(shared: &Shared, action_id: &str, payload_digest: [u8; 32], expired: bool) {
    let Ok(mut round) = shared.round.lock() else {
        return;
    };
    let same = matches!(
        &*round,
        Round::BoundPost(action)
            if action.id == action_id && action.approval.phone_digest == payload_digest
    );
    if same {
        *round = if expired {
            Round::Expired
        } else {
            Round::Inactive
        };
    }
}

/// 只读验拒发主体（worker 线程）：核对 BoundPost 身份、批准有效期、前台、
/// 冻结稿精确值、编辑器身份、附件与线程证明。任何一项不成立都只回稳定枚举，
/// 不做任何写/置前/导航调用。
fn verify_bound_post_inner(
    shared: &Shared,
    draft: Option<&PreparedDraft>,
    action_id: &str,
    thread_id: &str,
    payload_digest: [u8; 32],
) -> W4BoundPostVerdict {
    use W4BoundPostVerdict::*;
    let approval = {
        let Ok(round) = shared.round.lock() else {
            return BindingLost;
        };
        let Round::BoundPost(action) = &*round else {
            // 不是本轮绑定（已过期/已授权/未绑定）：只读判定，不改其他轮次状态。
            return BindingLost;
        };
        if action.id != action_id
            || action.approval.thread_a != thread_id
            || action.approval.phone_digest != payload_digest
        {
            return BindingLost;
        }
        action.approval.clone()
    };
    if approval.expired() || !approval.is_current(&shared.store) {
        retire_bound_post(shared, action_id, payload_digest, true);
        return DraftExpired;
    }
    let Some(prepared) = draft else {
        // BoundPost 但 worker 已无冻结稿（重启/被替换）：绑定事实已丢。
        retire_bound_post(shared, action_id, payload_digest, false);
        return BindingLost;
    };
    // 只读前台检查；需要置前也不调用，直接按无法确认处理。
    if !matches!(
        prepared.provider.foreground_check(&prepared.window),
        Ok(ForegroundCheck::AlreadyForeground)
    ) {
        retire_bound_post(shared, action_id, payload_digest, false);
        return Unknown;
    }
    let Ok(observation) = prepared
        .provider
        .sample_window_expecting(&prepared.window, &prepared.text)
    else {
        retire_bound_post(shared, action_id, payload_digest, false);
        return Unknown;
    };
    if observation.composer.editor_identity != prepared.editor_identity
        || observation.composer.has_attachment != Some(false)
        || observation.composer.draft == DraftState::Unknown
    {
        // 编辑器重建/附件出现/稿态不可读：证据已变，不能回“已有稿”。
        retire_bound_post(shared, action_id, payload_digest, false);
        return Unknown;
    }
    if observation.composer.draft == DraftState::Empty || !observation.composer.value_is_expected {
        retire_bound_post(shared, action_id, payload_digest, false);
        return DraftMissing;
    }
    if !prove_with_lineage(
        &prepared.target,
        &prepared.window,
        &observation.sample,
        &prepared.index,
        &prepared.lineage,
    ) {
        retire_bound_post(shared, action_id, payload_digest, false);
        return Unknown;
    }
    // 复审 Important B：本轮采样可能耗时。给出 `DraftPresent` 前必须重判**原票
    // 当前截止**与 prepare 冻结的 A/B 水位是否仍成立；任一项失效都不得再授权
    // 清稿，且不能让陈旧证据冒充“本轮桌面稿仍在”。
    if approval.expired()
        || !ticket_still_current(
            &shared.store.device_store(),
            action_id,
            &approval.device_id,
            &approval.thread_a,
        )
    {
        retire_bound_post(shared, action_id, payload_digest, true);
        return DraftExpired;
    }
    if !approval.is_current(&shared.store)
        || !formal_watermarks_current(&approval.thread_a, &prepared.lineage)
    {
        // A/B 正式水位无法再确认与 prepare 冻结值一致（或被改写/换代）：
        // 不猜，按无法确认处理并拒绝授权。
        retire_bound_post(shared, action_id, payload_digest, false);
        return Unknown;
    }
    // 本轮桌面稿仍在且证据未变：保留 BoundPost，交给持久拒绝读回后授权清一次。
    DraftPresent
}

#[cfg(not(any(test, feature = "uia-e2e")))]
fn formal_watermarks_current(thread: &str, lineage: &IndexLineage) -> bool {
    use super::{formal_watermark_from_index, RolloutFileWatcher, RolloutWatcher};
    use crate::services::codex_desktop_uia_support::formal_index_watermark;

    let Some(side) = codex_uia_scope::side_line_for(thread) else {
        return false;
    };
    [thread, side.as_str()].iter().all(|id| {
        lineage.get(id).is_some_and(|entry| {
            let baseline = formal_watermark_from_index(&entry.watermark);
            entry.watermark.is_complete()
                && RolloutFileWatcher
                    .exact_append(&baseline)
                    .is_ok_and(|append| formal_index_watermark(&append.end) == entry.watermark)
        })
    })
}

#[cfg(any(test, feature = "uia-e2e"))]
type TestWatermarkCheck = Arc<dyn Fn(&str, &IndexLineage) -> bool + Send + Sync>;
#[cfg(any(test, feature = "uia-e2e"))]
static TEST_WATERMARK_CHECK: Mutex<Option<TestWatermarkCheck>> = Mutex::new(None);

/// 测试可在最终扫描结束后注入 A/B 历史变更；调用方负责恢复为 None。缺钩即
/// fail-closed（返回 false），`uia-e2e` 宿主启动时默认安装恒真钩子。
#[cfg(any(test, feature = "uia-e2e"))]
pub(crate) fn set_test_watermark_check(check: Option<TestWatermarkCheck>) {
    *TEST_WATERMARK_CHECK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = check;
}

#[cfg(any(test, feature = "uia-e2e"))]
fn formal_watermarks_current(thread: &str, lineage: &IndexLineage) -> bool {
    let check = TEST_WATERMARK_CHECK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    check.is_some_and(|check| check(thread, lineage))
}

fn prepare(
    shared: &Shared,
    prepared_once: &mut bool,
    draft: &mut Option<PreparedDraft>,
    frozen_action_id: String,
    phone_digest: [u8; 32],
    foreground_deadline: Instant,
) -> PrepareOutcome {
    use PrepareOutcome::*;
    if *prepared_once {
        return NotCalled;
    }
    let Some(thread_a) = candidate_thread_a() else {
        return NotCalled;
    };
    let Some(device_id) = codex_uia_scope::approved_device() else {
        return NotCalled;
    };
    // T6 P1-1：prepare 只接受手机 `bind` 已持久化的用途元组。没有绑定/旧行 →
    // NotCalled，绝不代手机补造用途行，也不写桌面稿。
    let Some(purpose) = read_bound_purpose(&shared.store, &frozen_action_id, &device_id, &thread_a)
    else {
        return NotCalled;
    };
    // 本机验收者给出的正文必须就是手机 bind 时的实际正文：SHA-256 逐字节一致。
    if purpose.payload_digest != digest_hex(phone_digest) {
        return NotCalled;
    }
    // 原票必须仍开放、未过期、未登记，且与用途行冻结的摘要一致；approval 截止
    // 取「原票当前截止」与「用途行冻结截止」的较早者。
    let Some((ticket_digest, ticket_expires_at)) =
        open_ticket_row(&shared.store, &frozen_action_id, &device_id, &thread_a)
    else {
        return NotCalled;
    };
    if ticket_digest != purpose.ticket_digest {
        return NotCalled;
    }
    let expires_at = ticket_expires_at.min(purpose.expires_at);
    if now_ms() >= expires_at {
        return NotCalled;
    }
    let remaining = expires_at.saturating_sub(now_ms()).max(0) as u64;
    let approval = Approval {
        device_id,
        thread_a,
        phone_digest,
        frozen_action_id,
        purpose_revision: purpose.purpose_revision,
        draft_generation: purpose.draft_generation,
        draft_revision: purpose.draft_revision,
        ticket_digest: purpose.ticket_digest,
        expires_at,
        deadline: Instant::now() + Duration::from_millis(remaining),
    };
    if !approval.is_current(&shared.store) {
        return NotCalled;
    }
    let Some(inventory) = desktop_inventory(&approval.thread_a) else {
        return NotCalled;
    };
    let provider = inventory.provider;
    let target = inventory.target;
    let index = inventory.index;
    let lineage = inventory.lineage;
    #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
    let hooks = inventory.hooks;
    if !matches!(
        preflight_target_with_lineage(&target, &index, &lineage),
        PreflightOutcome::Ready(_)
    ) {
        return NotCalled;
    }
    let Ok(window) = provider.locate_host_window() else {
        return NotCalled;
    };
    // 等待用户自行切回原窗口，不占写租约，也不调用置前 API。
    loop {
        if Instant::now() >= foreground_deadline
            || approval.expired()
            || !approval.is_current(&shared.store)
        {
            return NotCalled;
        }
        match provider.foreground_check(&window) {
            Ok(ForegroundCheck::AlreadyForeground) => break,
            Ok(ForegroundCheck::NeedsForeground) => std::thread::sleep(Duration::from_millis(150)),
            Err(_) => return NotCalled,
        }
    }
    let Ok(_lease) = uia_host_single_flight().clone().try_lock_owned() else {
        return HostBusy;
    };
    if approval.expired()
        || !approval.is_current(&shared.store)
        || open_ticket_row(
            &shared.store,
            &approval.frozen_action_id,
            &approval.device_id,
            &approval.thread_a,
        )
        .is_none()
    {
        return NotCalled;
    }
    #[cfg(not(any(test, feature = "uia-e2e")))]
    let (index, lineage) = scoped_index_read();
    #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
    let (index, lineage) = match hooks.index.lock() {
        Ok(index) => (index.clone(), hooks.lineage.clone()),
        Err(_) => return NotCalled,
    };
    let Ok(obs) = provider.sample_window(&window) else {
        return NotCalled;
    };
    #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
    let idle = hooks.idle;
    #[cfg(not(any(test, feature = "uia-e2e")))]
    let idle = is_idle(&shared.store, &approval.thread_a);
    if observation_allows_write(&obs).is_err()
        || !prove_with_lineage(&target, &window, &obs.sample, &index, &lineage)
        || !idle
    {
        return NotCalled;
    }
    let editor_identity = obs.composer.editor_identity;
    let text = format!("Tuvis W4 {}", new_uuid());
    if <[u8; 32]>::from(Sha256::digest(text.as_bytes())) == approval.phone_digest {
        return NotCalled;
    }
    let prove =
        |sample: &WindowSample| prove_with_lineage(&target, &window, sample, &index, &lineage);
    // 缺钩/坏水位必须在**调用 provider 之前**拒绝：脚本/真实兼容 provider 可能在
    // 进入 permit 闭包前就已记录/发起填稿调用。闭包内的二次检查保留作 TOCTOU
    // 纵深（最终写点前仍复核一次）。
    if !formal_watermarks_current(&approval.thread_a, &lineage) {
        return NotCalled;
    }
    // T6 P1-1：用途行由手机 `bind` 在 prepare 之前持久化（上面已核稿）；这里
    // 不再代手机冻结/补造。写桌面稿前最后复核完整绑定元组仍未变化。
    if !matches!(
        read_bound_purpose(
            &shared.store,
            &approval.frozen_action_id,
            &approval.device_id,
            &approval.thread_a,
        ),
        Some(bound)
            if bound.purpose_revision == approval.purpose_revision
                && bound.draft_generation == approval.draft_generation
                && bound.draft_revision == approval.draft_revision
                && bound.ticket_digest == approval.ticket_digest
                && bound.payload_digest == digest_hex(approval.phone_digest)
    ) {
        return NotCalled;
    }
    *prepared_once = true;
    // P1-4：A/B 各一次精确读取两份**同读**戳（不另取基线戳）。取不到即零写。
    let Some(frozen_stamps) = frozen_history_stamps(&approval.thread_a, &lineage) else {
        return NotCalled;
    };
    let final_guard = || {
        if Instant::now() >= foreground_deadline
            || approval.expired()
            || !approval.is_current(&shared.store)
            || !ticket_still_current(
                &shared.store.device_store(),
                &approval.frozen_action_id,
                &approval.device_id,
                &approval.thread_a,
            )
            || !frozen_stamps.holds()
            || Instant::now() >= foreground_deadline
            || approval.expired()
        {
            return Err(UiaError::FillNotWritten);
        }
        Ok(())
    };
    match provider.fill_once(
        &window,
        &editor_identity,
        &text,
        &prove,
        &final_guard,
        &|f| {
            let gate = shared.store.uia_write_permit_gate();
            let _guard = gate.read().map_err(|_| UiaError::FillNotWritten)?;
            f()
        },
    ) {
        Ok(()) => {}
        Err(UiaError::FillNotWritten | UiaError::Sample(_)) => return NotCalled,
        Err(_) => return DraftUnconfirmed,
    }
    let Ok(after) = provider.sample_window_expecting(&window, &text) else {
        return DraftUnconfirmed;
    };
    if after.composer.editor_identity != editor_identity
        || after.composer.draft != DraftState::HasDraft
        || !after.composer.value_is_expected
        || after.composer.has_attachment != Some(false)
        || !prove(&after.sample)
    {
        return DraftUnconfirmed;
    }
    let Ok(mut round) = shared.round.lock() else {
        return DraftUnconfirmed;
    };
    *draft = Some(PreparedDraft {
        provider,
        target,
        window,
        editor_identity,
        text,
        index,
        lineage,
        #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
        hooks,
    });
    *round = Round::AwaitingPost(approval);
    // 从命令函数返回时 RAII 释放；线程继续保有 COM 对象，手机可取得同一租约。
    Prepared
}

/// P1-4：A/B 两份**同读**短期凭据（`ExactFormalSnapshot::stamp`）。
///
/// 侧别顺序固定为 [目标 A, 旁路 B]；两份都来自同一次精确读返回，绝不在此
/// 之后另取基线戳（那会把精确校验之后、取戳之前的同长改写认成未变化）。
struct FrozenHistoryStamps {
    target: VerifiedHistoryStamp,
    side: VerifiedHistoryStamp,
    /// 测试/回环宿主：复核所用的冻结血缘（合成磁带无真实文件可复查）。
    #[cfg(any(test, feature = "uia-e2e"))]
    hook_thread: String,
    #[cfg(any(test, feature = "uia-e2e"))]
    hook_lineage: IndexLineage,
}

impl FrozenHistoryStamps {
    /// 用同一精确读取器对 A/B 各读一次：末水位必须等于冻结 lineage 水位，
    /// 返回快照的同读戳。任一侧读失败/水位不符/无戳 → None，调用方零写。
    #[cfg(not(any(test, feature = "uia-e2e")))]
    fn capture(thread: &str, lineage: &IndexLineage) -> Option<Self> {
        use super::formal_watermark_from_index;
        let side = codex_uia_scope::side_line_for(thread)?;
        let read = |id: &str| {
            let entry = lineage.get(id)?;
            if !entry.watermark.is_complete() {
                return None;
            }
            let baseline = formal_watermark_from_index(&entry.watermark);
            let snapshot =
                crate::services::codex_desktop_uia_support::read_exact_formal_append(&baseline)
                    .ok()?;
            (snapshot.watermark == baseline).then_some(snapshot.stamp)
        };
        Some(Self {
            target: read(thread)?,
            side: read(side.as_str())?,
        })
    }

    /// 短许可内：只做两次 O(1) 复读戳复查（含 ChangeTime + 无等待映射点查）。
    #[cfg(not(any(test, feature = "uia-e2e")))]
    fn holds(&self) -> bool {
        use crate::services::codex_desktop_uia_support::verified_history_stamp_holds;
        verified_history_stamp_holds(&self.target) && verified_history_stamp_holds(&self.side)
    }

    /// 测试/回环宿主：合成磁带没有真实文件，沿用既有 `formal_watermarks_current`
    /// 钩为判据（「未变化正例」置真、「同长改写」置假），缺钩 fail-closed。
    #[cfg(any(test, feature = "uia-e2e"))]
    fn holds(&self) -> bool {
        formal_watermarks_current(&self.hook_thread, &self.hook_lineage)
    }
}

/// 测试/回环宿主：同读戳母体由合成 lineage 派生（无真实文件、无 ChangeTime）。
/// 只用于让 prepare/clear 走到短许可内的合成判据；生产不放宽。
#[cfg(any(test, feature = "uia-e2e"))]
fn frozen_history_stamps(thread: &str, lineage: &IndexLineage) -> Option<FrozenHistoryStamps> {
    use super::formal_watermark_from_index;
    // 合成载体：旁路取冻结血缘中非目标的首个完整条目（不读进程环境，避免
    // 单测共享进程里候选作用域缺席把正例误判为不可用）。
    let side = lineage
        .entries
        .iter()
        .find(|entry| entry.thread_id != thread && entry.watermark.is_complete())
        .map(|entry| entry.thread_id.clone())
        .or_else(|| codex_uia_scope::side_line_for(thread))?;
    let stamp = |id: &str| {
        let entry = lineage.get(id)?;
        if !entry.watermark.is_complete() {
            return None;
        }
        let baseline = formal_watermark_from_index(&entry.watermark);
        Some(VerifiedHistoryStamp::synthetic(baseline, 1))
    };
    if !formal_watermarks_current(thread, lineage) {
        // 冻结时钩已判「已改写」：连母体都不签发，调用方零写。
        return None;
    }
    Some(FrozenHistoryStamps {
        target: stamp(thread)?,
        side: stamp(side.as_str())?,
        hook_thread: thread.to_string(),
        hook_lineage: lineage.clone(),
    })
}

/// 生产：同读戳母体由真实 rollout 精确读（A/B 各一次）派生。
#[cfg(not(any(test, feature = "uia-e2e")))]
fn frozen_history_stamps(thread: &str, lineage: &IndexLineage) -> Option<FrozenHistoryStamps> {
    FrozenHistoryStamps::capture(thread, lineage)
}

fn clear(shared: &Shared, draft: &mut Option<PreparedDraft>, deadline: Instant) -> ClearOutcome {
    use ClearOutcome::*;
    let Some(prepared) = draft.as_ref() else {
        return NotCalled;
    };
    loop {
        if Instant::now() >= deadline {
            return NotCalled;
        }
        let authorized = shared.round.lock().is_ok_and(|round| {
            matches!(
                &*round,
                Round::Authorized(action)
                    if !action.approval.expired()
                        && action.approval.is_current(&shared.store)
            )
        });
        if !authorized {
            return NotCalled;
        }
        match prepared.provider.foreground_check(&prepared.window) {
            Ok(ForegroundCheck::AlreadyForeground) => break,
            Ok(ForegroundCheck::NeedsForeground) => std::thread::sleep(Duration::from_millis(150)),
            Err(_) => return NotCalled,
        }
    }
    let Ok(_lease) = uia_host_single_flight().clone().try_lock_owned() else {
        return NotCalled;
    };
    let action = {
        let Ok(mut round) = shared.round.lock() else {
            return NotCalled;
        };
        if !matches!(*round, Round::Authorized(_)) {
            return NotCalled;
        }
        // 进入复核即消耗授权，包括未调用、未知结果和未确认，不补清。
        let Round::Authorized(action) = std::mem::replace(&mut *round, Round::Inactive) else {
            return NotCalled;
        };
        action
    };
    let Some(draft) = draft.take() else {
        return NotCalled;
    };
    // 复审 Important B：清稿前重判**原票当前截止**（不得用 prepare 时冻结值）与
    // 批准有效期；票已过期/被封印 → 保稿、零 clear。
    if action.approval.expired()
        || !action.approval.is_current(&shared.store)
        || !ticket_still_current(
            &shared.store.device_store(),
            &action.id,
            &action.approval.device_id,
            &action.approval.thread_a,
        )
    {
        return NotCalled;
    }
    #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
    let (index, lineage, idle) = {
        let Ok(index) = draft.hooks.index.lock() else {
            return NotCalled;
        };
        (index.clone(), draft.hooks.lineage.clone(), draft.hooks.idle)
    };
    #[cfg(not(any(test, feature = "uia-e2e")))]
    let (index, lineage, idle) = {
        let (index, lineage) = scoped_index_read();
        (
            index,
            lineage,
            is_idle(&shared.store, &action.approval.thread_a),
        )
    };
    if !matches!(
        preflight_target_with_lineage(&draft.target, &index, &lineage),
        PreflightOutcome::Ready(_)
    ) || !matches_action(shared, &action.approval, &action.id, ActionState::Rejected)
        || !idle
        // 复审 Important B：当前 A/B 水位必须仍与 prepare 冻结值完全一致；
        // 重写/换代/增长或读不到都不授权清理。
        || !lineage_matches(&draft.lineage, &lineage, &action.approval.thread_a)
        || !formal_watermarks_current(&action.approval.thread_a, &draft.lineage)
    {
        return NotCalled;
    }
    // P1-4：清稿入口对 A/B 各一次精确读，直接采信同读戳作为许可内复查凭据
    // （不另取基线戳）；取不到即零 clear。
    let Some(frozen_stamps) = frozen_history_stamps(&action.approval.thread_a, &draft.lineage)
    else {
        return NotCalled;
    };
    // 最终写点的短守卫：只允许 O(1) 文件戳与单条 DB 查询，不做历史全文读取，
    // 也不枚举 UIA；由 provider 在最后一次 UIA 复读之后、writes.clear 之前执行。
    let final_guard = || {
        if Instant::now() >= deadline
            || action.approval.expired()
            || !action.approval.is_current(&shared.store)
            || !ticket_still_current(
                &shared.store.device_store(),
                &action.id,
                &action.approval.device_id,
                &action.approval.thread_a,
            )
            || !frozen_stamps.holds()
            || Instant::now() >= deadline
            || action.approval.expired()
        {
            return Err(UiaError::FillNotWritten);
        }
        Ok(())
    };
    // provider 对保留原对象重新采样，在写点比对精确稿，随后有界只读确认空态。
    match draft.provider.clear_exact(
        &draft.window,
        &draft.editor_identity,
        &draft.text,
        &|sample| prove_with_lineage(&draft.target, &draft.window, sample, &index, &lineage),
        &final_guard,
        &|f| {
            // 只持写许可读锁；截止/票据/批准/水位复核已移入 final_guard，
            // 确保它在 provider 最后一次 UIA 复读之后执行。
            let gate = shared.store.uia_write_permit_gate();
            let _guard = gate.read().map_err(|_| UiaError::FillNotWritten)?;
            f()
        },
    ) {
        Err(UiaError::FillNotWritten) => NotCalled,
        Err(_) | Ok(ClearTestDraftOutcome::OutcomeUnknown) => OutcomeUnknown,
        Ok(ClearTestDraftOutcome::ClearedUnconfirmed) => ClearedUnconfirmed,
        Ok(ClearTestDraftOutcome::ConfirmedEmpty) => ConfirmedEmpty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::pairing::{self, DeviceStore};
    use crate::services::codex_control::queue::now_ms;

    const DEVICE: &str = "synthetic-w4-device";
    const THREAD_A: &str = "synthetic-w4-thread-a";

    fn fixture() -> (ActionStore, Approval) {
        let store = ActionStore::new(DeviceStore::memory());
        store.device_store().with(|conn| {
            conn.execute(
                "INSERT INTO remote_devices
                   (id, name, ua, origin_ip, fingerprint, via, first_paired_at, last_seen_at, revoked)
                 VALUES (?1, 'synthetic', '', '', 'synthetic-w4-fp', 'lan', ?2, ?2, 0)",
                rusqlite::params![DEVICE, now_ms()],
            )
            .unwrap();
        });
        let approval = Approval {
            device_id: DEVICE.into(),
            thread_a: THREAD_A.into(),
            phone_digest: [1; 32],
            frozen_action_id: "synthetic-action".into(),
            purpose_revision: 1,
            draft_generation: "synthetic-generation".into(),
            draft_revision: 0,
            ticket_digest: "synthetic-ticket-digest".into(),
            expires_at: now_ms() + 60_000,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        (store, approval)
    }

    fn invalidate(store: &ActionStore, expired: bool) {
        store.device_store().with(|conn| {
            if expired {
                conn.execute(
                    "UPDATE remote_devices SET last_seen_at = ?2 WHERE id = ?1",
                    rusqlite::params![DEVICE, now_ms() - pairing::DEVICE_TTL_MS - 1000],
                )
                .unwrap();
            } else {
                assert_eq!(pairing::revoke_device(conn, DEVICE).unwrap(), 1);
            }
        });
    }

    fn write_gate(store: &ActionStore, approval: &Approval) -> bool {
        // 本机批准名单未改。只改变同一 ActionStore 里的配对事实。
        approval.is_current_in_scope(store, Some(THREAD_A), Some(DEVICE))
    }

    #[test]
    fn pairing_invalidated_during_final_scan_blocks_fill_and_clear() {
        use crate::services::codex_desktop_uia_windows::with_final_write_gate;
        use std::cell::Cell;

        for (original, replacement) in [("", "synthetic-w4-draft"), ("synthetic-w4-draft", "")] {
            for invalidation in [None, Some(false), Some(true)] {
                let (store, approval) = fixture();
                let scanned = Cell::new(false);
                let draft = Cell::new(original);
                let set_value_calls = Cell::new(0);
                assert!(write_gate(&store, &approval));

                let result = with_final_write_gate(
                    || {
                        // 线程证明已经通过，模拟最后一轮只读扫描期间配对状态变化。
                        if let Some(expired) = invalidation {
                            invalidate(&store, expired);
                        }
                        scanned.set(true);
                        Ok(replacement)
                    },
                    &|f| {
                        assert!(scanned.get());
                        if !write_gate(&store, &approval) {
                            return Err(UiaError::FillNotWritten);
                        }
                        f()
                    },
                    |value| {
                        set_value_calls.set(set_value_calls.get() + 1);
                        draft.set(value);
                        Ok(())
                    },
                );
                if invalidation.is_some() {
                    assert_eq!(result, Err(UiaError::FillNotWritten));
                    assert_eq!(set_value_calls.get(), 0);
                    assert_eq!(draft.get(), original);
                } else {
                    assert_eq!(result, Ok(()));
                    assert_eq!(set_value_calls.get(), 1);
                    assert_eq!(draft.get(), replacement);
                }
            }
        }
    }

    #[test]
    fn revoked_or_expired_before_prepare_allows_no_synthetic_fill() {
        for expired in [false, true] {
            let (store, approval) = fixture();
            assert!(write_gate(&store, &approval));
            invalidate(&store, expired);

            let mut set_value_calls = 0;
            if write_gate(&store, &approval) {
                set_value_calls += 1;
            }
            assert_eq!(set_value_calls, 0, "expired={expired}");
        }
    }

    /// Critical 2：用途读取必须区分「没有用途行」与「账本读错」。后者绝不能被
    /// `.ok().flatten()` 合并成 None，否则 W4 动作会回落普通发送链。
    #[test]
    fn persisted_purpose_is_three_state_missing_vs_unreadable() {
        let (store, _) = fixture();
        assert_eq!(
            persisted_purpose(
                store.device_store(),
                "missing-w4-action",
                DEVICE,
                THREAD_A,
                [0; 32],
                None,
            ),
            Ok(PersistedW4Purpose::None)
        );
        store.device_store().with(|conn| {
            conn.execute_batch(
                "ALTER TABLE codex_uia_w4_purpose RENAME TO codex_uia_w4_purpose_unreadable",
            )
            .unwrap();
        });
        assert_eq!(
            persisted_purpose(
                store.device_store(),
                "missing-w4-action",
                DEVICE,
                THREAD_A,
                [0; 32],
                None,
            ),
            Err(PurposeReadError::LedgerUnavailable)
        );
    }

    /// P1-4：同读戳母体必须来自冻结 lineage 的 A/B 水位；同长改写（钩判假）
    /// 时连母体都不签发 → 调用方零写。未变化时签发两份且许可内复查通过。
    #[cfg(any(test, feature = "uia-e2e"))]
    #[test]
    fn frozen_history_stamps_require_unchanged_watermarks_and_read_stamps() {
        use crate::services::codex_desktop_uia_proof::{IndexLineage, ThreadFormalLineage};
        use crate::services::codex_desktop_uia_support::{formal_index_watermark, FormalWatermark};

        fn watermark(thread: &str, identity: (u32, u64), len: u64) -> FormalWatermark {
            FormalWatermark {
                file_identity: identity,
                file_created: 17,
                session_meta_id: thread.to_string(),
                file_len: len,
                record_count: 1,
                prefix_sha256: [7; 32],
            }
        }
        // 合成旁路线固定由夹具给出（不读进程环境：单测共享进程里候选作用域常缺席）。
        const SIDE: &str = "synthetic-w4-side-b";
        let side = SIDE.to_string();
        let lineage = IndexLineage::new(vec![
            ThreadFormalLineage {
                thread_id: THREAD_A.to_string(),
                watermark: formal_index_watermark(&watermark(THREAD_A, (1, 101), 128)),
            },
            ThreadFormalLineage {
                thread_id: side.clone(),
                watermark: formal_index_watermark(&watermark(&side, (2, 202), 256)),
            },
        ]);
        set_test_watermark_check(Some(Arc::new(|_, _| true)));
        let stamps = frozen_history_stamps(THREAD_A, &lineage).expect("未变化必须签发同读戳");
        assert!(stamps.holds(), "未变化正例必须通过许可内复查");
        // 同长改写：钩置假 → 母体不签发，调用方零 SetValue/零 clear。
        set_test_watermark_check(Some(Arc::new(|_, _| false)));
        assert!(frozen_history_stamps(THREAD_A, &lineage).is_none());
        set_test_watermark_check(None);
    }

    /// P1-4：清稿短守卫只消费 prepare 冻结的同读戳；`holds` 为假时
    /// `clear_exact` 必须在真正清稿之前拒绝（零补清、保稿）。
    #[cfg(any(test, feature = "uia-e2e"))]
    #[test]
    fn clear_final_guard_uses_same_read_stamp_and_keeps_draft_on_change() {
        use crate::services::codex_desktop_uia_windows::with_final_write_gate;
        use std::cell::Cell;

        for changed in [false, true] {
            let read_stamp_holds = !changed;
            set_test_watermark_check(Some(Arc::new(move |_, _| read_stamp_holds)));
            let stored = Cell::new(Some("W4 原始临时稿"));
            let cleared = Cell::new(0usize);
            let outcome: Result<(), UiaError> = with_final_write_gate(
                || Ok(()),
                &|write| write(),
                |_| {
                    // 与真实 provider 同序：最后一次 UIA 复读之后、清稿之前。
                    if changed {
                        return Err(UiaError::FillNotWritten);
                    }
                    cleared.set(cleared.get() + 1);
                    stored.set(None);
                    Ok(())
                },
            );
            if changed {
                assert_eq!(outcome, Err(UiaError::FillNotWritten));
                assert_eq!(cleared.get(), 0, "改写后不得补清");
                assert_eq!(stored.get(), Some("W4 原始临时稿"), "原稿必须保留");
            } else {
                assert_eq!(outcome, Ok(()));
                assert_eq!(cleared.get(), 1, "未变化只清一次");
                assert_eq!(stored.get(), None);
            }
        }
        set_test_watermark_check(None);
    }

    #[test]
    fn revoked_or_expired_after_refusal_authorization_allows_no_synthetic_clear() {
        for expired in [false, true] {
            let (store, approval) = fixture();
            assert!(write_gate(&store, &approval));
            let round = Round::Authorized(Action {
                approval,
                id: "synthetic-original-action".into(),
            });
            invalidate(&store, expired);

            let Round::Authorized(action) = round else {
                unreachable!();
            };
            let mut draft = "synthetic-w4-draft";
            let mut set_value_calls = 0;
            if write_gate(&store, &action.approval) {
                set_value_calls += 1;
                draft = "";
            }
            assert_eq!(set_value_calls, 0, "expired={expired}");
            assert_eq!(draft, "synthetic-w4-draft");
        }
    }
}
