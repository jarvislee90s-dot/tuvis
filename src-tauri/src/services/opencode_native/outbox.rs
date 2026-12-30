//! 本地待发的生命周期与同会话派发许可。暂停本地不会停止原生已受理项。
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};

use super::NativeHub;

/// 仅测试/隔离夹具：worker 在真实派发回调前的一次性屏障。旧代 worker 可被扣住，
/// 放行后必须仍按 epoch/token 复核；生产恒直通。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub(crate) struct WorkerCallbackHold {
    pub reached: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    armed: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
impl WorkerCallbackHold {
    // 当前无调用方：保留给 worker 代际隔离夹具接入时构造；类型本身仅测试 cfg，局部 allow 不改生产行为。
    #[allow(dead_code)]
    pub(crate) fn new() -> Self {
        Self {
            reached: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            armed: std::sync::atomic::AtomicBool::new(true),
        }
    }
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
static WORKER_CALLBACK_HOLD: Mutex<Option<Arc<WorkerCallbackHold>>> = Mutex::new(None);

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
// 当前无调用方：保留给 worker 代际隔离夹具接入；局部 allow 避免 -D warnings 误报。
#[allow(dead_code)]
pub(crate) fn arm_worker_callback_hold_for_tests(hold: Arc<WorkerCallbackHold>) {
    *WORKER_CALLBACK_HOLD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hold);
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
async fn pass_worker_callback_hold_for_tests() {
    let hold = WORKER_CALLBACK_HOLD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(hold) = hold {
        if hold.armed.swap(false, Ordering::SeqCst) {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }
}

/// worker 退出时清 ready 标记（仅当仍是自己那一代，不误清新 worker）。
struct OutboxReadyGuard {
    hub: std::sync::Weak<NativeHub>,
    token: u64,
}

impl Drop for OutboxReadyGuard {
    fn drop(&mut self) {
        if let Some(hub) = self.hub.upgrade() {
            // ready 的发布/清除与监听撤销共用同一终验锁；这里只做同步 CAS，
            // 无 await、无回调、不取 DB 锁。
            let gate = hub.ownership_gate();
            let _ = hub.outbox_runtime().ready_token.compare_exchange(
                self.token,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            drop(gate);
            #[cfg(any(windows, target_os = "macos"))]
            hub.retire_stale_s8_reads();
        }
    }
}

pub(crate) struct OutboxRuntime {
    pub enabled: AtomicBool,
    pub epoch: AtomicU64,
    /// 当前真正在运行的 worker 所属监听 token（0 = 无 ready worker）。
    pub ready_token: AtomicU64,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// (store epoch, listener token, worker)。listener token 0 = 非 Windows 生命周期。
    task: Mutex<Option<(u64, u64, tokio::task::JoinHandle<()>)>>,
    /// 逐 scope 的轻量退避：针对 `Active`/`Unknown` 队首记录 `(head_action_id, next_allowed, streak)`，
    /// 避免在 1 Hz tick 下无限高频空转观察。
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    scope_backoff: Mutex<HashMap<String, (String, std::time::Instant, u32)>>,
}

/// `start_outbox_gated` 在同一所有权闸内的决定：启动、已运行、拒绝旧装配。
enum StartOutboxDecision {
    Start(u64),
    Running,
    Refused,
}

impl Default for OutboxRuntime {
    fn default() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            epoch: AtomicU64::new(0),
            ready_token: AtomicU64::new(0),
            locks: Mutex::new(HashMap::new()),
            task: Mutex::new(None),
            scope_backoff: Mutex::new(HashMap::new()),
        }
    }
}

impl OutboxRuntime {
    pub fn session_lock(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .unwrap()
            .entry(session_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

impl NativeHub {
    pub(crate) fn stop_outbox(&self) {
        // 与最后一次 claim 共用连接互斥：先停止则不能取得写权，已 claim 则继续唯一一次落账。
        // ready 清零与监听撤销共用单终验锁；锁序与动作首次持久化一致（DB → gate）。
        self.store().with(|_| {
            let _gate = self.ownership_gate();
            self.outbox_runtime().enabled.store(false, Ordering::SeqCst);
            self.outbox_runtime().ready_token.store(0, Ordering::SeqCst);
            self.outbox_runtime().epoch.fetch_add(1, Ordering::SeqCst);
        });
        #[cfg(any(windows, target_os = "macos"))]
        self.retire_stale_s8_reads();
    }

    /// 只停止**指定监听令牌启动**的 worker。旧装配收尾只允许回收自己那一代，
    /// 不能把新一代已发布的 worker 一起停掉。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn stop_outbox_for_listener(&self, listener_token: u64) {
        if listener_token == 0 {
            return;
        }
        // task → DB → gate 必须同一临界区：先在 task 锁内确认 owner，再在同一
        // 临界区复核 slot owner/epoch 后才改 enabled/epoch。旧实现先释放 task 锁，
        // 可能在新 worker 已替换槽后仍按旧 stop 把新一代关掉。
        let slot = self
            .outbox_runtime()
            .task
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.store().with(|_| {
            let _gate = self.ownership_gate();
            let runtime = self.outbox_runtime();
            // 新监听已经接替时，旧 worker 会因令牌不匹配自然退出。
            // 此时再推进 epoch 会误杀正在等待它退出的新代恢复任务。
            #[cfg(target_os = "macos")]
            if matches!(self.http_bound_token(), current if current != 0 && current != listener_token) {
                return;
            }
            let current_epoch = runtime.epoch.load(Ordering::SeqCst);
            let owns = slot.as_ref().is_some_and(|(epoch, token, _)| {
                *token == listener_token && *epoch == current_epoch
            });
            if !owns {
                return;
            }
            runtime.enabled.store(false, Ordering::SeqCst);
            if runtime.ready_token.load(Ordering::SeqCst) == listener_token {
                runtime.ready_token.store(0, Ordering::SeqCst);
            }
            runtime.epoch.fetch_add(1, Ordering::SeqCst);
        });
        drop(slot);
        self.retire_stale_s8_reads();
    }

    /// 等指定监听的 worker 真正退出。
    ///
    /// worker 可能已 claim 或已写出：**绝不 abort、绝不把超时当作安全排空**。等待期
    /// 句柄始终留在槽内，超时只返回错误；重试仍等待同一个任务（同一退出凭据）。
    #[cfg(any(windows, target_os = "macos"))]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) async fn wait_outbox_listener_stopped(
        &self,
        listener_token: u64,
        wait: std::time::Duration,
    ) -> Result<(), String> {
        if listener_token == 0 {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let state = {
                let slot = self
                    .outbox_runtime()
                    .task
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match slot.as_ref() {
                    Some((_, token, task)) if *token == listener_token => Some(task.is_finished()),
                    // 本代任务不在槽内：已被新一代替换或从未启动。
                    _ => None,
                }
            };
            match state {
                None => return Ok(()),
                Some(true) => {
                    let mut slot = self
                        .outbox_runtime()
                        .task
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if slot
                        .as_ref()
                        .is_some_and(|(_, token, _)| *token == listener_token)
                    {
                        slot.take();
                    }
                    return Ok(());
                }
                Some(false) => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("OPENCODE_OUTBOX_WORKER_DRAIN_TIMEOUT".into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

/// 已确认发送的冻结快照。原始命令保留指纹，附件使用专属只读副本。
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct FrozenSend {
    pub command: super::types::NativeCommand,
    pub attachment_paths: Vec<String>,
    pub send: super::types::SendPayload,
}

/// 冻结附件副本内容摘要证据的 JSON 键（与 [`FrozenSend`] **平铺**存放）。
///
/// 之所以作为平铺的可选键而不是 `FrozenSend` 的字段：既有测试夹具直接以结构体
/// 字面量构造 `FrozenSend`（三字段），新增字段会破坏其编译；平铺键让旧行反序列化
/// 与结构体形状都保持不变，同时把「初始发送」与「队列重投」绑定到同一份内容证据。
pub(crate) const ATTACHMENT_SHA256_KEY: &str = "attachment_sha256";

impl FrozenSend {
    /// 解析冻结载荷 JSON，并取回附件摘要证据。
    ///
    /// * `Ok((frozen, None))` = 旧行（无证据键）：调用方对带附件的派发必须
    ///   fail-closed，不得无证据续派；
    /// * `Ok((frozen, Some(digests)))` = 本实现写入的证据（`digests.len()` 必须与
    ///   `frozen.attachment_paths.len()` 相等，调用方另行核对）；
    /// * `Err` = JSON 或证据形状不合法（同样按 fail-closed 处理）。
    pub(crate) fn attachment_digests_from_json(
        json: &str,
    ) -> Result<(Self, Option<Vec<String>>), serde_json::Error> {
        let value: serde_json::Value = serde_json::from_str(json)?;
        let digests = match value.get(ATTACHMENT_SHA256_KEY) {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Array(items)) => {
                let mut digests = Vec::with_capacity(items.len());
                for item in items {
                    let Some(digest) = item.as_str() else {
                        return Err(<serde_json::Error as serde::de::Error>::custom(
                            "attachment_sha256 entries must be strings",
                        ));
                    };
                    digests.push(digest.to_owned());
                }
                Some(digests)
            }
            Some(_) => {
                return Err(<serde_json::Error as serde::de::Error>::custom(
                    "attachment_sha256 evidence must be an array",
                ))
            }
        };
        let frozen = serde_json::from_value(value)?;
        Ok((frozen, digests))
    }
}

/// 序列化冻结载荷：附件摘要证据以平铺可选键写入（空证据不写键，旧行格式不变）。
pub(crate) fn frozen_json_with_attachment_digests(
    frozen: &FrozenSend,
    attachment_sha256: &[String],
) -> Result<String, serde_json::Error> {
    #[derive(serde::Serialize)]
    struct FrozenSendWithDigests<'a> {
        #[serde(flatten)]
        frozen: &'a FrozenSend,
        #[serde(skip_serializing_if = "Option::is_none")]
        attachment_sha256: Option<&'a [String]>,
    }
    serde_json::to_string(&FrozenSendWithDigests {
        frozen,
        attachment_sha256: (!attachment_sha256.is_empty()).then_some(attachment_sha256),
    })
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxView {
    pub action_id: String,
    pub owner: &'static str,
    pub state: super::types::ActionState,
    pub text_summary: String,
    /// 完整原文（仅本地未派发项的 `command_json` 可读；用于「重新编辑」回填，
    /// 绝不用 120 字摘要冒充原文）。原生已受理/孤儿项为 None。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub attachment_count: u64,
    pub reason_code: Option<String>,
    /// 本地 outbox 行的不透明修订号（绑定属主、作用域、动作 ID、目标路由、行状态与冻结载荷摘要）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_revision: Option<String>,
}

/// 从冻结的 `command_json` 取回完整正文（兼容 `FrozenSend` 与裸 `NativeCommand`）。
fn outbox_command_text(raw: Option<&str>) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(raw?).ok()?;
    let text = value
        .pointer("/send/text")
        .or_else(|| value.pointer("/command/operation/text"))
        .or_else(|| value.pointer("/operation/text"))?
        .as_str()?;
    (!text.is_empty()).then(|| text.to_owned())
}

/// 旧无逐窗绑定待处理项 DTO（B9 / B10）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyOutboxItem {
    pub action_id: String,
    pub state: super::types::ActionState,
    pub operation: String,
    pub text_summary: String,
    pub attachment_count: u64,
    pub reason_code: Option<String>,
    pub paused: bool,
    pub is_owner: bool,
    pub owner_revoked: bool,
    pub live_dispatching: bool,
    pub can_withdraw_to_draft: bool,
    pub can_archive_revoked: bool,
}

impl From<crate::database::dao::opencode_outbox::LegacyUnscopedItem> for LegacyOutboxItem {
    fn from(value: crate::database::dao::opencode_outbox::LegacyUnscopedItem) -> Self {
        Self {
            action_id: value.action_id,
            state: value.state,
            operation: value.operation,
            text_summary: value.text_summary,
            attachment_count: value.attachment_count,
            reason_code: value.reason_code,
            paused: value.paused,
            is_owner: value.is_owner,
            owner_revoked: value.owner_revoked,
            live_dispatching: value.live_dispatching,
            can_withdraw_to_draft: value.can_withdraw_to_draft,
            can_archive_revoked: value.can_archive_revoked,
        }
    }
}

/// 独立「撤回并取回草稿」响应 DTO（B10）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyWithdrawResponse {
    pub action_id: String,
    pub state: super::types::ActionState,
    pub reason_code: String,
    pub draft_text: String,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxSnapshot {
    pub session_id: String,
    pub revision: u64,
    pub paused: bool,
    pub items: Vec<OutboxView>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fifo_pending: bool,
    /// B9：旧无逐窗 `scope` / `windows_send_binding` 的遗留未决项（向后兼容数组，默认空）。
    #[serde(default)]
    pub legacy_items: Vec<LegacyOutboxItem>,
}

impl NativeHub {
    pub fn outbox_view(
        &self,
        session: &crate::session::Session,
    ) -> Result<OutboxSnapshot, super::types::NativeError> {
        let directory = std::fs::canonicalize(&session.project_path)
            .unwrap_or_else(|_| std::path::PathBuf::from(&session.project_path));
        if !directory.is_absolute() {
            return Err(super::types::NativeError::new(
                super::actions::action_codes::STORE_FAILED,
                "outbox target unavailable",
            ));
        }
        self.outbox_view_for_target(&session.id, &directory.to_string_lossy())
    }

    pub(crate) fn outbox_view_for_target(
        &self,
        session_id: &str,
        directory: &str,
    ) -> Result<OutboxSnapshot, super::types::NativeError> {
        self.outbox_view_for_target_inner(None, session_id, directory)
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn outbox_view_for_target_for_device(
        &self,
        device_id: &str,
        session_id: &str,
        directory: &str,
    ) -> Result<OutboxSnapshot, super::types::NativeError> {
        self.outbox_view_for_target_inner(Some(device_id), session_id, directory)
    }

    fn outbox_view_for_target_inner(
        &self,
        device_id: Option<&str>,
        session_id: &str,
        directory: &str,
    ) -> Result<OutboxSnapshot, super::types::NativeError> {
        // **只读视图不触发任何恢复/写库**（2026-12-03 架构裁决）：`action_store()`
        // 现在是零 IO 构造，这里也不再回退到 `with_epoch`/恢复路径。
        let _ = self.action_store();
        self.store().with(|conn| {
            if let Some(device) = device_id {
                if !crate::remote::pairing::device_valid_checked(conn, device, chrono::Utc::now().timestamp_millis())? {
                    return Err(rusqlite::Error::InvalidQuery);
                }
            }
            let (revision,paused)=crate::database::dao::opencode_outbox::target_state_conn(conn,session_id,directory)?;
            let mut statement=conn.prepare("SELECT o.action_id,o.text_summary,o.attachment_count,o.command_json FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id WHERE o.session_id=?1 AND a.directory=?2
                AND (?3 IS NULL OR (a.device_id=?3 AND a.windows_send_binding IS NULL AND a.attribution_track IS NOT 'physical_v2'
                    AND NOT EXISTS(SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id=a.action_id)))
                ORDER BY o.seq")?;
            let rows=statement.query_map(rusqlite::params![session_id,directory,device_id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,Option<String>>(3)?)))?;
            let mut items=Vec::new();
            for row in rows {
                let (action_id,text_summary,attachment_count,command_json)=row?;
                if let Some(action)=crate::database::dao::opencode_actions::get_action_conn(conn,&action_id)? {
                    let local=matches!(action.state,super::types::ActionState::Queued|super::types::ActionState::NotSent);
                    let owner=if local {"tuvis"} else {"native"};
                    let row_revision=crate::database::dao::opencode_outbox::compute_current_outbox_row_revision_conn(conn,&action_id,false)?;
                    items.push(OutboxView {action_id,owner,state:action.state,text_summary,text:outbox_command_text(command_json.as_deref()),attachment_count:attachment_count as u64,reason_code:action.reason_code,row_revision});
                }
            }
            // D-N5-2（孤儿待发项）：客户端在门轮被中止（10s 超时/页面离场）会在账本留下
            // `not_sent` 且无放弃理由的行——reserve 已落、claim 从未发生、**从未出网**，
            // 但没有 outbox 行（载荷未冻结），既不可见也不可撤回，还计入未决谓词挡重选。
            // 这里把它们作为本地项（owner=tuvis）呈现：正文不可得（账本只存指纹）⇒
            // text_summary 留空，由前端以受控文案如实标注「正文未知」，不冒充原文。
            // 撤回出口见 `execute_local_outbox_pinned` / `retract_in_transaction`。
            let mut orphans=conn.prepare("SELECT a.action_id FROM opencode_native_actions a WHERE a.session_id=?1 AND a.directory=?2 AND a.state='not_sent' AND a.reason_code IS NULL
                AND (?3 IS NULL OR (a.device_id=?3 AND a.windows_send_binding IS NULL AND a.attribution_track IS NOT 'physical_v2'
                    AND NOT EXISTS(SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id=a.action_id)))
                AND NOT EXISTS (SELECT 1 FROM opencode_outbox o WHERE o.action_id=a.action_id) ORDER BY a.created_at ASC, a.action_id ASC")?;
            let orphan_rows=orphans.query_map(rusqlite::params![session_id,directory,device_id],|r|r.get::<_,String>(0))?;
            for row in orphan_rows {
                let action_id=row?;
                if let Some(action)=crate::database::dao::opencode_actions::get_action_conn(conn,&action_id)? {
                    let row_revision=crate::database::dao::opencode_outbox::compute_current_outbox_row_revision_conn(conn,&action_id,false)?;
                    items.push(OutboxView {action_id,owner:"tuvis",state:action.state,text_summary:String::new(),text:None,attachment_count:0,reason_code:action.reason_code,row_revision});
                }
            }
            let legacy_items = match device_id {
                Some(dev) => crate::database::dao::opencode_outbox::list_legacy_unscoped_items_with_epoch_conn(
                    conn,
                    dev,
                    session_id,
                    Some(self.action_store().epoch()),
                    chrono::Utc::now().timestamp_millis(),
                )?
                .into_iter()
                .filter(|row| row.is_owner)
                .map(LegacyOutboxItem::from)
                .collect(),
                None => Vec::new(),
            };
            Ok::<_,rusqlite::Error>(OutboxSnapshot {session_id:session_id.to_owned(),revision,paused,items,legacy_items,fifo_pending:false})
        }).map_err(|_|super::types::NativeError::new(super::actions::action_codes::STORE_FAILED,"outbox unavailable"))
    }

    /// 独立「撤回并取回草稿」入口（B10）：仅撤回缺失逐窗绑定的旧 `queued` 发送行，
    /// 绝不放宽 `rebind_outbox`。
    pub fn withdraw_legacy_queued_to_draft(
        &self,
        device_id: &str,
        session_id: &str,
        action_id: &str,
    ) -> Result<LegacyWithdrawResponse, super::types::NativeError> {
        use super::actions::action_codes;
        use super::types::{codes, NativeError};
        use crate::database::dao::opencode_outbox::{
            withdraw_legacy_queued_to_draft_in_transaction, LegacyWithdrawOutcome,
        };
        let now = chrono::Utc::now().timestamp_millis();
        self.store().with(|conn| {
            let tx = conn
                .unchecked_transaction()
                .map_err(|_| NativeError::new(action_codes::STORE_FAILED, "outbox unavailable"))?;
            match crate::remote::pairing::device_valid_checked(&tx, device_id, now) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(NativeError::new(
                        codes::OC_UNAUTHORIZED,
                        "device is no longer paired",
                    ))
                }
                Err(_) => {
                    return Err(NativeError::new(
                        codes::OC_READ_BUSY,
                        "device authorization is not readable",
                    ))
                }
            }
            let outcome = withdraw_legacy_queued_to_draft_in_transaction(
                &tx, device_id, session_id, action_id, now,
            )
            .map_err(|_| NativeError::new(action_codes::STORE_FAILED, "outbox unavailable"))?;
            match outcome {
                LegacyWithdrawOutcome::Withdrawn(res) => {
                    tx.commit().map_err(|_| {
                        NativeError::new(action_codes::STORE_FAILED, "outbox unavailable")
                    })?;
                    Ok(LegacyWithdrawResponse {
                        action_id: res.action_id,
                        state: res.state,
                        reason_code: res.reason_code,
                        draft_text: res.draft_text,
                    })
                }
                LegacyWithdrawOutcome::NotFound => Err(NativeError::new(
                    action_codes::NOT_FOUND,
                    "native action not found",
                )),
                LegacyWithdrawOutcome::NotEligible => Err(NativeError::new(
                    action_codes::CONFLICT,
                    "only legacy unscoped queued send items can be withdrawn to draft",
                )),
            }
        })
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn windows_outbox_view(
        &self,
        device: &str,
        session_id: &str,
        binding_token: &str,
    ) -> Result<OutboxSnapshot, super::types::NativeError> {
        use super::types::{codes, ActionState, NativeError};
        use crate::database::dao::{opencode_actions as actions, opencode_outbox as queue};
        let stale = || {
            NativeError::new(
                codes::OC_BINDING_STALE,
                "the original local queue binding is not available",
            )
        };
        let failed = |_| {
            NativeError::new(
                super::actions::action_codes::STORE_FAILED,
                "outbox unavailable",
            )
        };
        // 503 统一：设备授权三态分离——Ok(false)=确定撤权/无行才返回 OC_BINDING_STALE；
        // Err(_)=SQLite 锁忙/查询失败是「读不出」，必须 OC_READ_BUSY（可重试），
        // 绝不折成 OC_STORE_FAILED 或 OC_BINDING_STALE（后者会让前端误判为永久撤权）。
        let busy =
            |_| NativeError::new(codes::OC_READ_BUSY, "device authorization is not readable");
        self.store().with(|conn| {
            match crate::remote::pairing::device_valid_checked(conn, device, chrono::Utc::now().timestamp_millis()) {
                Ok(true) => {}
                Ok(false) => return Err(stale()),
                Err(error) => return Err(busy(error)),
            }
            let credential = queue::windows_credential(conn, device, session_id, binding_token)
                .map_err(failed)?.ok_or_else(stale)?;
            let (revision, paused) = conn.query_row("SELECT revision,paused FROM opencode_windows_queue_scopes WHERE scope=?1",
                [&credential.scope], |r| Ok((r.get::<_,i64>(0)?, r.get(1)?))).map_err(failed)?;
            let revision = u64::try_from(revision).map_err(|_| failed(rusqlite::Error::IntegralValueOutOfRange(0, revision)))?;
            let mut statement = conn.prepare("SELECT a.action_id,COALESCE(o.text_summary,''),COALESCE(o.attachment_count,0),o.command_json
                FROM opencode_windows_queue_actions x JOIN opencode_native_actions a ON a.action_id=x.action_id
                LEFT JOIN opencode_outbox o ON o.action_id=a.action_id AND o.session_id=a.session_id
                WHERE x.scope=?1 AND a.session_id=?2 AND a.device_id=?3 AND x.route_version IS ?4
                AND (o.action_id IS NOT NULL OR (a.operation IN ('send','rebind_outbox') AND a.state='not_sent' AND a.reason_code IS NULL))
                ORDER BY o.seq IS NULL,o.seq,a.created_at,a.action_id").map_err(failed)?;
            let rows = statement.query_map(rusqlite::params![credential.scope,session_id,device,credential.route_version],
                |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,Option<String>>(3)?))).map_err(failed)?;
            let mut items = Vec::new();
            for row in rows {
                let (action_id,text_summary,attachment_count,command_json) = row.map_err(failed)?;
                let attachment_count = u64::try_from(attachment_count)
                    .map_err(|_| failed(rusqlite::Error::IntegralValueOutOfRange(2, attachment_count)))?;
                if let Some(action) = actions::get_action_conn(conn, &action_id).map_err(failed)? {
                    let owner = if matches!(action.state, ActionState::Queued | ActionState::NotSent) { "tuvis" } else { "native" };
                    let row_revision = queue::compute_current_outbox_row_revision_conn(conn, &action_id, true)
                        .map_err(failed)?;
                    let reason_code=if action.state==ActionState::Queued && queue::queue_continuity(conn,&action_id).map_err(failed)?.manual_only
                        && !super::actions::permanently_blocked_queued_reason(action.reason_code.as_deref()){
                        Some("previous_dispatch_manual_only".to_string())
                    }else{action.reason_code};
                    items.push(OutboxView { action_id, owner,
                        state: action.state, text_summary, text: outbox_command_text(command_json.as_deref()), attachment_count, reason_code, row_revision });
                }
            }
            let legacy_items = queue::list_legacy_unscoped_items_with_epoch_conn(
                conn,
                device,
                session_id,
                Some(self.action_store().epoch()),
                chrono::Utc::now().timestamp_millis(),
            )
            .map_err(failed)?
            .into_iter()
            .filter(|row| row.is_owner)
            .map(LegacyOutboxItem::from)
            .collect();
            #[cfg(target_os = "macos")]
            let fifo_pending = credential.identity.window_identity.is_some()
                && credential.identity.project_id.is_some()
                && credential.route_version.is_some()
                && credential.identity.current_route(conn).map_err(failed)? == Some(credential.route_version)
                && queue::scoped_fifo_pending(conn,session_id,&credential.scope,credential.route_version).map_err(failed)?;
            #[cfg(not(target_os = "macos"))]
            let fifo_pending = false;
            Ok(OutboxSnapshot {session_id:session_id.to_owned(),revision,paused,items,legacy_items,fifo_pending})
        })
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn windows_outbox_worker_scopes(
        &self,
    ) -> Result<Vec<(String, String, String)>, super::types::NativeError> {
        if !self.outbox_runtime().enabled.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        let candidates = self.store().with(|conn| {
            // 逐窗路径不再 JOIN 旧 SID 路由表：先找每个 `(scope, session_id, directory)`
            // 的真实队首 `MIN(o.seq)`，再排除队首本身带永久拒绝原因（或正在 dispatching）的 scope；
            // 避免把永久阻断的队首在 GROUP BY 前滤掉而误选第二行导致每轮空转唤醒。
            let mut stmt = conn.prepare(
                "SELECT x.scope, a.session_id, a.directory, o.action_id, a.state, a.reason_code
                 FROM opencode_windows_queue_actions x
                 JOIN opencode_windows_queue_scopes t ON t.scope = x.scope
                 JOIN opencode_outbox o ON o.action_id = x.action_id
                 JOIN opencode_native_actions a ON a.action_id = o.action_id AND a.session_id = o.session_id
                 WHERE t.paused = 0
                   AND a.state IN ('queued', 'dispatching')
                   AND o.seq = (
                       SELECT MIN(o2.seq)
                       FROM opencode_windows_queue_actions x2
                       JOIN opencode_outbox o2 ON o2.action_id = x2.action_id
                       JOIN opencode_native_actions a2 ON a2.action_id = o2.action_id AND a2.session_id = o2.session_id
                       WHERE x2.scope = x.scope
                         AND a2.session_id = a.session_id
                         AND a2.directory = a.directory
                         AND a2.state IN ('queued', 'dispatching')
                   )
                 ORDER BY o.seq",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (scope, session_id, directory, head_action_id, head_state, head_reason) = row?;
                if head_state == "dispatching"
                    || super::actions::permanently_blocked_queued_reason(head_reason.as_deref())
                {
                    continue;
                }
                let previous = crate::database::dao::opencode_outbox::candidate_previous_turn(
                    conn,
                    &session_id,
                    &directory,
                    &head_action_id,
                    &scope,
                )?;
                // 仅被明确中断的队首停止轮询；Active/Unknown 仍唤醒以便 flush 执行
                // 只读观察并持久化自然结束/中断证据，实际派发仍由 flush 与 claim 双重校验。
                #[cfg(all(test, target_os = "macos"))]
                if previous == PreviousTurn::Interrupted {
                    skip_probe::skipped(&head_action_id, &scope);
                }
                if previous != PreviousTurn::Interrupted {
                    out.push((scope, session_id, directory, head_action_id, previous));
                }
            }
            Ok::<_, rusqlite::Error>(out)
        }).map_err(|_| super::types::NativeError::new(super::actions::action_codes::STORE_FAILED, "outbox unavailable"))?;

        let now = std::time::Instant::now();
        let mut backoff = self
            .outbox_runtime()
            .scope_backoff
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut out = Vec::new();
        for (scope, session_id, directory, head_action_id, previous) in candidates {
            if matches!(previous, PreviousTurn::Active | PreviousTurn::Unknown) {
                if let Some((last_head, next_allowed, streak)) = backoff.get_mut(&scope) {
                    if *last_head == head_action_id {
                        if now < *next_allowed {
                            continue;
                        }
                        *streak = streak.saturating_add(1).min(3);
                        let delay_secs = match *streak {
                            1 => 2,
                            2 => 4,
                            _ => 8,
                        };
                        *next_allowed = now + std::time::Duration::from_secs(delay_secs);
                    } else {
                        *last_head = head_action_id;
                        *streak = 0;
                        *next_allowed = now + std::time::Duration::from_secs(2);
                    }
                } else {
                    backoff.insert(
                        scope.clone(),
                        (head_action_id, now + std::time::Duration::from_secs(2), 0),
                    );
                }
            } else {
                backoff.remove(&scope);
            }
            out.push((scope, session_id, directory));
        }
        Ok(out)
    }

    /// 远程生命周期中的唯一后台消费者；不依赖 watch/详情页订阅。
    pub fn start_outbox(
        self: &Arc<Self>,
        sessions: Arc<dyn Fn() -> Vec<crate::session::Session> + Send + Sync>,
    ) {
        #[cfg(windows)]
        {
            let _ = sessions;
            log::warn!("opencode outbox: listener token required on Windows");
        }
        #[cfg(not(windows))]
        self.start_outbox_gated(sessions, None, None);
    }

    /// 生产入口：worker 只服务本次 HTTP 监听；令牌失效/换代即退出，
    /// 绝不跨监听继续消费队列（只读页面因此可与写就绪独立判定）。
    #[cfg(any(windows, target_os = "macos"))]
    pub fn start_outbox_for_listener(
        self: &Arc<Self>,
        sessions: Arc<dyn Fn() -> Vec<crate::session::Session> + Send + Sync>,
        listener_token: u64,
    ) {
        if listener_token == 0 {
            return;
        }
        self.start_outbox_gated(sessions, Some(listener_token), None);
    }

    pub(crate) fn outbox_previous_worker_running(
        &self,
        expected_epoch: u64,
        listener: u64,
    ) -> bool {
        self.outbox_runtime()
            .task
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(|(epoch, token, task)| {
                (*epoch != expected_epoch || *token != listener) && !task.is_finished()
            })
    }

    pub(crate) fn resume_outbox_at_epoch(
        self: &Arc<Self>,
        sessions: Arc<dyn Fn() -> Vec<crate::session::Session> + Send + Sync>,
        listener_token: u64,
        expected_epoch: u64,
    ) {
        #[cfg(any(windows, target_os = "macos"))]
        if listener_token == 0 {
            return;
        }
        self.start_outbox_gated(
            sessions,
            (listener_token != 0).then_some(listener_token),
            Some(expected_epoch),
        );
    }

    fn start_outbox_gated(
        self: &Arc<Self>,
        sessions: Arc<dyn Fn() -> Vec<crate::session::Session> + Send + Sync>,
        listener_token: Option<u64>,
        expected_epoch: Option<u64>,
    ) {
        let action_store = self.action_store();
        let runtime = self.outbox_runtime();
        let worker_listener = listener_token.unwrap_or(0);
        let mut slot = runtime.task.lock().unwrap();
        // owner 校验、enabled/epoch 提交与槽判定在同一所有权闸内完成：
        // 旧装配（旧 listener token）不得重置 enabled，也不得覆盖存活的新代 worker
        // 槽（覆盖会丢失新 worker 的退出凭据，使停服误报已排空）。
        let decision = self.store().with(|conn| {
            let _gate = self.ownership_gate();
            if !super::policy::remote_enabled_conn(self.store(), conn) {
                return StartOutboxDecision::Refused;
            }
            #[cfg(windows)]
            if worker_listener == 0 || self.http_bound_token() != worker_listener {
                return StartOutboxDecision::Refused;
            }
            #[cfg(target_os = "macos")]
            if listener_token.is_some()
                && (worker_listener == 0 || self.http_bound_token() != worker_listener)
            {
                return StartOutboxDecision::Refused;
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            let _ = &listener_token;
            let epoch = runtime.epoch.load(Ordering::SeqCst);
            if expected_epoch.is_some_and(|expected| expected != epoch) {
                return StartOutboxDecision::Refused;
            }
            if let Some((existing, token, task)) = slot.as_ref() {
                if !task.is_finished() {
                    if *existing == epoch && *token == worker_listener {
                        return StartOutboxDecision::Running;
                    }
                    // 存活的不同代 worker：拒绝覆盖，保留其槽位与退出凭据。
                    return StartOutboxDecision::Refused;
                }
            }
            // DB → 单终验锁贯穿恢复提交；撤权不能在终验和提交之间插队。
            if let Err(error) = action_store.recover_for_owner(conn) {
                log::error!("opencode native action recovery refused at outbox start: {error}");
                return StartOutboxDecision::Refused;
            }
            runtime.enabled.store(true, Ordering::SeqCst);
            StartOutboxDecision::Start(epoch)
        });
        let epoch = match decision {
            StartOutboxDecision::Start(epoch) => epoch,
            StartOutboxDecision::Running | StartOutboxDecision::Refused => return,
        };
        // 撤权发生在终验之后、spawn 之前时，不启动旧代消费者。
        if runtime.epoch.load(Ordering::SeqCst) != epoch || !runtime.enabled.load(Ordering::SeqCst)
        {
            log::warn!(
                "opencode outbox: owner changed during recovery (epoch now {}), not spawning worker for epoch {}",
                runtime.epoch.load(Ordering::SeqCst),
                epoch
            );
            return;
        }
        let weak = Arc::downgrade(self);
        let ready_hub = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            // spawn 之前不发布 ready：worker 首次被 poll、确认本代仍启用且监听令牌
            // 一致后才置位。发布与停服 ready 清零共用单终验锁，避免「任务已创建但
            // 尚不可消费」被当成写就绪。
            {
                let Some(hub) = weak.upgrade() else {
                    return;
                };
                let _gate = hub.ownership_gate();
                if !hub.outbox_runtime().enabled.load(Ordering::SeqCst)
                    || hub.outbox_runtime().epoch.load(Ordering::SeqCst) != epoch
                {
                    return;
                }
                if listener_token.is_some() {
                    #[cfg(any(windows, target_os = "macos"))]
                    if hub.http_bound_token() != worker_listener {
                        return;
                    }
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let _ = &listener_token;
                }
                hub.outbox_runtime()
                    .ready_token
                    .store(worker_listener, Ordering::SeqCst);
            }
            let _ready = OutboxReadyGuard {
                hub: ready_hub,
                token: worker_listener,
            };
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                interval.tick().await;
                let Some(hub) = weak.upgrade() else {
                    return;
                };
                if !hub.outbox_runtime().enabled.load(Ordering::SeqCst)
                    || hub.outbox_runtime().epoch.load(Ordering::SeqCst) != epoch
                {
                    return;
                }
                if listener_token.is_some() {
                    #[cfg(any(windows, target_os = "macos"))]
                    if hub.http_bound_token() != listener_token.unwrap_or(0) {
                        return;
                    }
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let _ = &listener_token;
                }
                #[cfg(any(windows, target_os = "macos"))]
                hub.refresh_deferred_s8();
                #[cfg(any(windows, target_os = "macos"))]
                if hub.windows_native_entry_available() {
                    #[cfg(all(test, target_os = "macos"))]
                    let result = skip_probe::WORKER.sync_scope((worker_listener, epoch), || {
                        hub.windows_outbox_worker_scopes()
                    });
                    #[cfg(not(all(test, target_os = "macos")))]
                    let result = hub.windows_outbox_worker_scopes();
                    if let Ok(scopes) = result {
                        for (scope, id, directory) in scopes {
                            if hub.outbox_runtime().epoch.load(Ordering::SeqCst) != epoch {
                                return;
                            }
                            // 仅测试：旧代 worker 可在真实派发前被扣住；放行后仍须
                            // 复核 epoch/token 才能消费队列。
                            #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                            pass_worker_callback_hold_for_tests().await;
                            if hub.outbox_runtime().epoch.load(Ordering::SeqCst) != epoch {
                                return;
                            }
                            #[cfg(windows)]
                            if hub.http_bound_token() != worker_listener {
                                return;
                            }
                            #[cfg(target_os = "macos")]
                            if listener_token.is_some() && hub.http_bound_token() != worker_listener
                            {
                                return;
                            }
                            let card = super::actions::session_card(&id, &directory);
                            if let Err(error) = hub
                                .flush_outbox_for_worker(
                                    &card,
                                    epoch,
                                    Some(&scope),
                                    worker_listener,
                                )
                                .await
                            {
                                log::debug!("OpenCode scoped outbox retained: {}", error.code);
                            }
                        }
                    }
                    #[cfg(windows)]
                    continue;
                }
                // H1（后台不能清除拒绝原因后悄悄投递）：带永久拒绝原因的排队项
                //（换窗 CAS 拒绝 / 附件内容证据拒绝）不计入 pending、不唤醒循环——
                // 跳过语义与 flush 逐项查询同源，二者都必须排除同一原因集合。
                // D26 / 双端防双消费：旧单槽循环严格排除已进入逐窗作用域的记录。
                let pending=hub.store().with(|conn| conn.query_row("SELECT EXISTS(SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id JOIN opencode_outbox_targets t ON t.session_id=a.session_id AND t.directory=a.directory WHERE a.state='queued' AND a.windows_send_binding IS NULL AND NOT EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = a.action_id) AND t.paused=0 AND (a.reason_code IS NULL OR (a.reason_code<>?1 AND a.reason_code<>?2 AND a.reason_code<>?3)) AND o.command_json IS NOT NULL AND EXISTS (SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1'))",[crate::services::opencode_native::types::codes::OC_ROUTE_WINDOW_MISMATCH,crate::services::opencode_native::types::codes::OC_ATTACHMENT_REFUSED,crate::services::opencode_native::types::codes::OC_WINDOW_SCOPE_SHARED],|r|r.get::<_,bool>(0)).unwrap_or(false));
                if !pending {
                    continue;
                }
                let source = sessions.clone();
                let mut cards = tokio::task::spawn_blocking(move || source())
                    .await
                    .unwrap_or_default();
                // 持久待发项的原目标不随看板下卡而消失；逐会话用最早排队行的
                // 目录恢复寻址，flush 仍逐项核验原服务代际和设备，不以此授权写入。
                let queued = hub.store().with(|conn| {
                    let mut stmt = conn.prepare("SELECT a.session_id,a.directory FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id JOIN opencode_outbox_targets t ON t.session_id=a.session_id AND t.directory=a.directory WHERE a.state='queued' AND a.windows_send_binding IS NULL AND NOT EXISTS (SELECT 1 FROM opencode_windows_queue_actions x WHERE x.action_id = a.action_id) AND t.paused=0 AND (a.reason_code IS NULL OR (a.reason_code<>?1 AND a.reason_code<>?2 AND a.reason_code<>?3)) AND o.command_json IS NOT NULL AND EXISTS (SELECT 1 FROM settings WHERE key='opencode.outbox_target_schema_version' AND value='1') ORDER BY o.seq")?;
                    let rows = stmt.query_map([crate::services::opencode_native::types::codes::OC_ROUTE_WINDOW_MISMATCH,crate::services::opencode_native::types::codes::OC_ATTACHMENT_REFUSED,crate::services::opencode_native::types::codes::OC_WINDOW_SCOPE_SHARED], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
                    rows.collect::<Result<Vec<_>, _>>()
                });
                if let Ok(queued) = queued {
                    let queued_ids: std::collections::HashSet<_> =
                        queued.iter().map(|(id, _)| id.clone()).collect();
                    cards.retain(|card| {
                        card.agent_type != crate::session::AgentType::OpenCode
                            || !queued_ids.contains(&card.id)
                    });
                    let mut seen = std::collections::HashSet::new();
                    for (id, directory) in queued {
                        if seen.insert((id.clone(), directory.clone())) {
                            cards.push(super::actions::session_card(&id, &directory));
                        }
                    }
                }
                for session in cards
                    .iter()
                    .filter(|s| s.agent_type == crate::session::AgentType::OpenCode)
                {
                    if hub.outbox_runtime().epoch.load(Ordering::SeqCst) != epoch {
                        return;
                    }
                    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                    pass_worker_callback_hold_for_tests().await;
                    if hub.outbox_runtime().epoch.load(Ordering::SeqCst) != epoch {
                        return;
                    }
                    if let Err(error) = hub.flush_outbox_at_epoch(session, epoch).await {
                        log::debug!("OpenCode outbox retained: {}", error.code);
                    }
                }
            }
        });
        // 旧代任务若在唯一写途中，让它自然落账；epoch 闸禁止它开始下一次写。
        *slot = Some((epoch, worker_listener, task));
    }
}

#[cfg(all(test, windows))]
mod listener_gate_tests {
    use super::*;
    use crate::remote::pairing::DeviceStore;
    use crate::services::opencode_native::types::DiscoveryInput;

    fn hub(temp: &tempfile::TempDir) -> Arc<NativeHub> {
        Arc::new(NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: temp.path().join("missing-service.json"),
                home: temp.path().to_path_buf(),
            },
            Arc::new(|_| None),
            None,
            None,
        ))
    }

    #[tokio::test]
    async fn zero_listener_token_does_not_start_outbox_task() {
        let temp = tempfile::tempdir().unwrap();
        let hub = hub(&temp);

        hub.start_outbox_for_listener(Arc::new(Vec::new), 0);

        assert!(hub.outbox_runtime().task.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn superseded_listener_token_stops_outbox_task() {
        let temp = tempfile::tempdir().unwrap();
        let hub = hub(&temp);
        let old_token = hub.reserve_listener_token_for_tests();
        let current_token = hub.reserve_listener_token_for_tests();
        assert_ne!(old_token, 0);
        assert_ne!(old_token, current_token);
        hub.bind_http_listener_for_tests("127.0.0.1", 0, current_token)
            .await
            .expect("绑定隔离监听器");
        assert_eq!(hub.http_bound_token(), current_token);

        hub.start_outbox_for_listener(Arc::new(Vec::new), old_token);
        assert!(
            hub.outbox_runtime().task.lock().unwrap().is_none(),
            "旧监听令牌在 Windows 上必须在派发前直接拒绝，不启动 outbox 任务"
        );
    }
}

/// 上一回合终态证据（T6 / A09）：缺证据一律映射为 `Unknown`，绝不当成 `NoPreviousProven`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviousTurn {
    NoPreviousProven,
    NaturalEnd,
    Active,
    Interrupted,
    Unknown,
}

impl PreviousTurn {
    pub(crate) fn from_evidence(raw: Option<&str>) -> Self {
        match raw {
            Some("no_previous_proven") => Self::NoPreviousProven,
            Some("natural_end") => Self::NaturalEnd,
            Some("active") => Self::Active,
            Some("interrupted") => Self::Interrupted,
            _ => Self::Unknown,
        }
    }
}

/// 原窗自动续派与跨窗队首候选共用的冻结契约门。瞬时读失败不等于契约失配。
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn frozen_contract_matches(saved: Option<&str>, live: &str) -> bool {
    let live = live.trim();
    !live.is_empty() && saved.map(str::trim) == Some(live)
}

/// 逐回合自动派发判定（T6 / A09）。
pub(crate) fn auto_dispatchable(
    previous: PreviousTurn,
    idle: bool,
    pending_clear: bool,
    paused: bool,
    claim_open: bool,
) -> bool {
    matches!(
        previous,
        PreviousTurn::NoPreviousProven | PreviousTurn::NaturalEnd
    ) && idle
        && pending_clear
        && !paused
        && claim_open
}

#[cfg(test)]
mod turn_dispatch_tests {
    use super::*;

    #[test]
    fn per_op_never_auto_dispatches_after_interruption() {
        use PreviousTurn::*;
        for prev in [Active, Interrupted, Unknown] {
            assert!(!auto_dispatchable(prev, true, true, false, true));
        }
        for prev in [NoPreviousProven, NaturalEnd] {
            assert!(auto_dispatchable(prev, true, true, false, true));
            assert!(!auto_dispatchable(prev, true, false, false, true));
            assert!(!auto_dispatchable(prev, true, true, true, true));
            assert!(!auto_dispatchable(prev, true, true, false, false));
        }
    }

    #[test]
    fn per_op_missing_turn_evidence_maps_to_unknown() {
        assert_eq!(PreviousTurn::from_evidence(None), PreviousTurn::Unknown);
        assert_eq!(PreviousTurn::from_evidence(Some("")), PreviousTurn::Unknown);
        assert_eq!(
            PreviousTurn::from_evidence(Some("unexpected")),
            PreviousTurn::Unknown
        );
        assert_eq!(
            PreviousTurn::from_evidence(Some("natural_end")),
            PreviousTurn::NaturalEnd
        );
        assert_eq!(
            PreviousTurn::from_evidence(Some("interrupted")),
            PreviousTurn::Interrupted
        );
        assert_eq!(
            PreviousTurn::from_evidence(Some("no_previous_proven")),
            PreviousTurn::NoPreviousProven
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) mod skip_probe;
