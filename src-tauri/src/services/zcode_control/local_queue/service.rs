use super::super::types::{TargetKey, ZResult};
use super::{
    host::QueueHostPort,
    store::SqlLocalQueueStore,
    types::{EnqueueCommand, EnqueueReceipt, PredecessorEvidence, PriorityQueueExpectation},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::Notify;

pub(crate) trait QueueRuntimeGate: Send + Sync {
    fn remote_enabled(&self) -> bool;
    fn device_valid(&self, device_id: &str) -> bool;
    fn shutting_down(&self) -> bool;
}
#[allow(dead_code)]
enum FlushFailure {
    Preflight(super::super::types::ZcodeError),
    Other(super::super::types::ZcodeError),
}
impl From<super::super::types::ZcodeError> for FlushFailure {
    fn from(error: super::super::types::ZcodeError) -> Self {
        Self::Other(error)
    }
}
impl FlushFailure {
    #[cfg(test)]
    fn into_error(self) -> super::super::types::ZcodeError {
        match self {
            Self::Preflight(e) | Self::Other(e) => e,
        }
    }
}
fn preflight_failure(error: super::super::types::ZcodeError) -> FlushFailure {
    if error.is(super::super::types::codes::NOT_READY)
        || error.is(super::super::types::codes::OFFLINE)
    {
        FlushFailure::Preflight(error)
    } else {
        FlushFailure::Other(error)
    }
}
/// F06：插队停止/发送前对官方队列处置做**同一份新鲜视图**上的裁决。
///
/// 判据与发送路径的 `command::resolve_held_queue` 同口径：
/// - `inputRouting.mode="choice"` 且官方队列非空 → 必须显式携带 `held_queue`；
/// - 携带 `held_queue` → `expectedQueueItemIds` 必须与官方完整 ID 列表及顺序逐项相等；
/// - 当前不是 choice+非空却携带 `held_queue` → 同样拒绝（不回放陈旧处置）。
///
/// 所有拒绝统一复用既有冻结码 `invalid_action`（手机刷新后重新选择），绝不悄悄清空
/// 官方队列或由本服务自行补处置。返回值只含经本次 CAS 验证的副本，供发送端口原样携带。
fn validated_held_queue(
    held: Option<&super::super::types::HeldQueueChoice>,
    view: &super::super::types::SessionView,
) -> ZResult<Option<super::super::types::HeldQueueChoice>> {
    use super::super::types::codes;
    // R04：未知队列不是已知空队列。即使当前不要求 heldQueue，也必须在任何
    // stop/send 认领前拒绝；后续停止/发送端口仍用同一期待值复核 known 漂移。
    if !view.queue.known {
        return Err(super::super::types::ZcodeError::of(codes::NOT_READY));
    }
    // R04（C01）：**丢条的投影不是完整有序队列**。缺 `queueItemId`/`text` 的官方
    // 条目会被 `parse_queue` 跳过——若只查 `known`，残缺的 `items` 会被
    // `PriorityQueueExpectation::capture` 当成身份、并在 `matches` 里用同一份残缺
    // 投影自证一致。这里要求投影不残损（`projection_consistent`：`known` 且
    // 无丢条、ID 唯一），否则一律按未就绪拒绝（零 stop / 零 send / 本地项保持待发）。
    if !view.queue.projection_consistent() {
        return Err(super::super::types::ZcodeError::of(codes::NOT_READY));
    }
    let requires_choice = PriorityQueueExpectation::requires_choice(view)
        .ok_or_else(|| super::super::types::ZcodeError::of(codes::NOT_READY))?;
    match (held, requires_choice) {
        (None, true) | (Some(_), false) => {
            Err(super::super::types::ZcodeError::of(codes::INVALID_ACTION))
        }
        (None, false) => Ok(None),
        (Some(choice), true) => {
            let matches = choice.expected_queue_item_ids.len() == view.queue.items.len()
                && choice
                    .expected_queue_item_ids
                    .iter()
                    .map(String::as_str)
                    .eq(view.queue.items.iter().map(|item| item.input_id.as_str()));
            if matches {
                Ok(Some(choice.clone()))
            } else {
                Err(super::super::types::ZcodeError::of(codes::INVALID_ACTION))
            }
        }
    }
}
#[cfg(test)]
type BeforePriorityHook = Arc<dyn Fn(&str) + Send + Sync>;

pub(crate) struct ZcodeQueueService {
    store: SqlLocalQueueStore,
    host: Arc<dyn QueueHostPort>,
    gate: Arc<dyn QueueRuntimeGate>,
    started: AtomicBool,
    cleanup_started: AtomicBool,
    stopped: AtomicBool,
    wake: Notify,
    #[cfg(test)]
    queue_events: tokio::sync::broadcast::Sender<String>,
    cleanup_wake: Notify,
    shutdown_wake: Notify,
    activation_wake: Notify,
    activation_lock: tokio::sync::Mutex<()>,
    activation_requests: std::sync::atomic::AtomicU64,
    activation_processed: std::sync::atomic::AtomicU64,
    activation_force_requests: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    activation_invocations: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    before_priority_port: std::sync::Mutex<Option<BeforePriorityHook>>,
    observations: std::sync::Mutex<
        std::collections::BTreeMap<String, Vec<super::types::ExecutionObservation>>,
    >,
    manual_claim_failures:
        std::sync::Mutex<std::collections::BTreeMap<String, super::types::StopFailure>>,
    recovered: tokio::sync::Mutex<bool>,
}

struct QueueEventGuard {
    #[cfg(test)]
    sender: tokio::sync::broadcast::Sender<String>,
    host: Arc<dyn QueueHostPort>,
    session_id: String,
}
impl Drop for QueueEventGuard {
    fn drop(&mut self) {
        #[cfg(test)]
        let _ = self.sender.send(self.session_id.clone());
        self.host.publish_queue_change(&self.session_id);
    }
}
impl ZcodeQueueService {
    pub(crate) fn new(
        store: SqlLocalQueueStore,
        host: Arc<dyn QueueHostPort>,
        gate: Arc<dyn QueueRuntimeGate>,
    ) -> Self {
        Self {
            store,
            host,
            gate,
            started: AtomicBool::new(false),
            cleanup_started: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            wake: Notify::new(),
            #[cfg(test)]
            queue_events: tokio::sync::broadcast::channel(64).0,
            cleanup_wake: Notify::new(),
            shutdown_wake: Notify::new(),
            activation_wake: Notify::new(),
            activation_lock: tokio::sync::Mutex::new(()),
            activation_requests: std::sync::atomic::AtomicU64::new(0),
            activation_processed: std::sync::atomic::AtomicU64::new(0),
            activation_force_requests: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            activation_invocations: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            before_priority_port: std::sync::Mutex::new(None),
            observations: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            manual_claim_failures: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            recovered: tokio::sync::Mutex::new(false),
        }
    }
    fn remember_manual_claim_failure(&self, request_id: &str, failure: super::types::StopFailure) {
        const MAX_PENDING_FAILURES: usize = 128;
        let mut pending = self
            .manual_claim_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !pending.contains_key(request_id) && pending.len() >= MAX_PENDING_FAILURES {
            return;
        }
        pending.insert(request_id.to_owned(), failure);
    }
    pub(crate) fn store(&self) -> SqlLocalQueueStore {
        self.store.clone()
    }
    pub(crate) async fn recovery_ready(&self) -> bool {
        *self.recovered.lock().await
    }
    pub(crate) async fn recover(&self) -> ZResult<()> {
        let mut recovered = self.recovered.lock().await;
        if *recovered {
            return Ok(());
        }
        let claims = self.store.recover(chrono::Utc::now().timestamp_millis())?;
        for recovery in claims {
            let claim = recovery.dispatch;
            if let Some(receipt) = self
                .host
                .receipt(&claim.ctx.action_id, &claim.ctx.device_id)
                .await?
            {
                if matches!(
                    receipt.state,
                    super::super::types::ActionState::Accepted
                        | super::super::types::ActionState::Rejected
                        | super::super::types::ActionState::Noop
                        | super::super::types::ActionState::SendFailed
                        | super::super::types::ActionState::Unknown
                ) {
                    self.store.settle_dispatch(
                        &claim,
                        &receipt,
                        chrono::Utc::now().timestamp_millis(),
                    )?;
                }
            }
        }
        // 只读原停止动作回执；恢复永不使用旧目标重新发帧，也不凭回执自动解除人工核对。
        for pending in self.store.pending_priority_recovery()? {
            let _ = self
                .host
                .receipt(&pending.stop_action_id, &pending.device_id)
                .await?;
        }
        self.store
            .mark_restart_unconfirmed(chrono::Utc::now().timestamp_millis())?;
        *recovered = true;
        Ok(())
    }
    pub(crate) fn start_cleanup(self: &Arc<Self>) {
        if self.cleanup_started.swap(true, Ordering::SeqCst) || self.stopped.load(Ordering::SeqCst)
        {
            return;
        }
        let cleaner = self.clone();
        tokio::spawn(async move {
            loop {
                if cleaner.stopped.load(Ordering::SeqCst) {
                    break;
                }
                let now = chrono::Utc::now().timestamp_millis();
                let deadline = match cleaner.store.cleanup_expired_edits(now).and_then(|count| {
                    if count > 0 {
                        #[cfg(test)]
                        let _ = cleaner.queue_events.send(String::new());
                        cleaner.host.publish_queue_change("");
                    }
                    cleaner.store.next_edit_expiry()
                }) {
                    Ok(deadline) => deadline,
                    Err(_) => {
                        log::warn!("queue edit snapshot cleanup failed");
                        Some(now.saturating_add(1000))
                    }
                };
                let delay = deadline.map(|at| {
                    std::time::Duration::from_millis(
                        at.saturating_sub(chrono::Utc::now().timestamp_millis())
                            .max(0) as u64,
                    )
                });
                tokio::select! {
                    _ = cleaner.cleanup_wake.notified() => {},
                    _ = cleaner.store.expiry_changed().notified() => {},
                    _ = async { match delay { Some(d) => tokio::time::sleep(d).await, None => std::future::pending::<()>().await } } => {},
                }
            }
        });
    }
    pub(crate) fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) || self.stopped.load(Ordering::SeqCst) {
            return;
        }
        self.start_cleanup();
        let service = self.clone();
        tokio::spawn(async move {
            let mut delay = std::time::Duration::from_millis(100);
            loop {
                if service.stopped.load(Ordering::SeqCst) {
                    break;
                }
                let mut retry = false;
                match service.store.pending_targets() {
                    Ok(keys) => {
                        for key in keys {
                            if service.stopped.load(Ordering::SeqCst) {
                                break;
                            }
                            let result = service.flush_one_inner(&key).await;
                            #[cfg(test)]
                            let _ = service.queue_events.send(key.session_id.clone());
                            service.host.publish_queue_change(&key.session_id);
                            match result {
                                Ok(()) => {}
                                Err(FlushFailure::Preflight(_)) => retry = true,
                                Err(FlushFailure::Other(_)) => {
                                    log::warn!("queue flush failed; no automatic retry")
                                }
                            }
                        }
                    }
                    Err(_) => {
                        log::warn!("queue pending target read failed");
                        retry = true;
                    }
                }
                if retry
                    && !service.stopped.load(Ordering::SeqCst)
                    && service.gate.remote_enabled()
                    && !service.gate.shutting_down()
                {
                    tokio::select! { _ = service.wake.notified() => {}, _ = tokio::time::sleep(delay) => {} }
                    delay = delay
                        .saturating_mul(2)
                        .min(std::time::Duration::from_secs(5));
                } else {
                    delay = std::time::Duration::from_millis(100);
                    service.wake.notified().await;
                }
            }
        });
    }
    #[cfg(test)]
    pub(crate) fn activation_call_count(&self) -> usize {
        self.activation_invocations.load(Ordering::SeqCst)
    }
    #[cfg(test)]
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
    pub(crate) fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.wake.notify_one();
        self.cleanup_wake.notify_one();
        self.shutdown_wake.notify_one();
        self.activation_wake.notify_one();
    }
    pub(crate) async fn wait_shutdown(&self) {
        if !self.stopped.load(Ordering::SeqCst) {
            self.shutdown_wake.notified().await;
        }
    }
    pub(crate) fn wake_all(&self) {
        self.wake.notify_one();
        self.cleanup_wake.notify_one();
        self.activation_wake.notify_one();
    }
    #[cfg(test)]
    pub(crate) fn subscribe_queue(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.queue_events.subscribe()
    }
    pub(crate) fn notify(&self, key: &TargetKey) {
        #[cfg(test)]
        let _ = self.queue_events.send(key.session_id.clone());
        self.host.publish_queue_change(&key.session_id);
        self.wake.notify_one();
        self.cleanup_wake.notify_one();
    }
    pub(crate) async fn prioritize(
        self: &Arc<Self>,
        actor: &super::types::QueueActor,
        cmd: super::types::PriorityCommand,
    ) -> ZResult<super::types::QueueOperationView> {
        let actor = actor.clone();
        let request_id = cmd.request_id.clone();
        let worker = self.clone();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        let task_actor = actor.clone();
        let mut task =
            tokio::spawn(async move { worker.prioritize_inner(&task_actor, cmd, deadline).await });
        match tokio::time::timeout_at(deadline, &mut task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(super::super::types::ZcodeError::of(
                super::super::types::codes::NOT_READY,
            )),
            Err(_) => self.store.operation(&actor, &request_id)?.ok_or_else(|| {
                super::super::types::ZcodeError::of(super::super::types::codes::NOT_READY)
            }),
        }
    }
    async fn prioritize_inner(
        &self,
        actor: &super::types::QueueActor,
        cmd: super::types::PriorityCommand,
        deadline: tokio::time::Instant,
    ) -> ZResult<super::types::QueueOperationView> {
        use super::super::types::{codes, ActionContext, ActionReceipt, ActionState, ZcodeError};
        use super::types::{ItemCommand, PriorityEnd};
        let key = self.store.item_key(actor, &cmd.item_id)?;
        let lock = self.host.session_lock(&key);
        let _guard = lock.lock().await;
        if tokio::time::Instant::now() >= deadline {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        let now = || chrono::Utc::now().timestamp_millis();
        let owner = self.store.begin_priority(actor, &cmd, now())?;
        let _event_guard = QueueEventGuard {
            #[cfg(test)]
            sender: self.queue_events.clone(),
            host: self.host.clone(),
            session_id: key.session_id.clone(),
        };
        #[cfg(test)]
        let _ = self.queue_events.send(key.session_id.clone());
        self.host.publish_queue_change(&key.session_id);
        if !owner.is_owner {
            if owner.operation.state == super::types::QueueOperationState::InFlight {
                match self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStop,
                    now(),
                ) {
                    Ok(()) => return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap()),
                    Err(error) if error.is(codes::INVALID_ACTION) => {}
                    Err(error) => return Err(error),
                }
            }
            return Ok(owner.operation);
        }
        let before = async {
            if self.stopped.load(Ordering::SeqCst)
                || self.gate.shutting_down()
                || !self.gate.remote_enabled()
                || !self.gate.device_valid(&actor.device_id)
            {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            let bound = self
                .host
                .read(&key, std::time::Duration::from_secs(2))
                .await?;
            let fresh = self
                .host
                .refresh_target(&key, std::time::Duration::from_secs(2))
                .await?;
            if fresh != bound.target
                || !bound.view.ready
                || !bound.view.pending.is_empty()
                || bound.view.control.is_none()
            {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            // D24：只有宿主矩阵已确认可发送/可终止的路径才给可操作入口。
            // 插队最终要么直接发所选项，要么「先终止当前回合再发所选项」；两者
            // 都必须在**动作前**过能力闸，避免走到 stop 端口才被拒成死路。
            let capability_error = |flag: &super::super::types::CapabilityFlag| ZcodeError {
                code: flag
                    .reason_code
                    .clone()
                    .unwrap_or_else(|| codes::NEEDS_EVIDENCE.to_owned()),
            };
            if !bound.view.capabilities.send.enabled {
                return Err(capability_error(&bound.view.capabilities.send));
            }
            let idle = bound
                .view
                .control
                .as_ref()
                .is_some_and(|control| control.active_works.is_empty());
            if !idle && !bound.view.capabilities.interrupt.enabled {
                return Err(capability_error(&bound.view.capabilities.interrupt));
            }
            Ok(bound)
        }
        .await;
        let bound = match before {
            Ok(v) => v,
            Err(e) => {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStopFailure {
                        code: e.code.clone(),
                    },
                    now(),
                )?;
                return Err(e);
            }
        };
        let matches = match self
            .store
            .priority_item_matches_target(actor, &cmd, &bound.target)
        {
            Ok(matches) => matches,
            Err(error) => {
                let _ = self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStopFailure {
                        code: error.code.clone(),
                    },
                    now(),
                );
                return Err(error);
            }
        };
        if !matches {
            self.store.finish_priority_safe(
                actor,
                &cmd.request_id,
                PriorityEnd::BeforeStopFailure {
                    code: codes::NO_SESSION.into(),
                },
                now(),
            )?;
            return Err(ZcodeError::of(codes::NO_SESSION));
        }
        match self
            .store
            .attachments_valid(&key, Some(&cmd.item_id), &bound.target.workspace_path)
        {
            Ok(true) => {}
            result => {
                let error = match result {
                    Ok(false) => ZcodeError::of(codes::ATTACHMENT_MISSING),
                    Err(error) => error,
                    Ok(true) => unreachable!(),
                };
                let _ = self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStopFailure {
                        code: error.code.clone(),
                    },
                    now(),
                );
                return Err(error);
            }
        }
        self.observe_bound(&key, &bound)?;
        let works = &bound.view.control.as_ref().unwrap().active_works;
        // 同帧新鲜终态已在 observe_bound 收口；仍有的未核对屏障一律拒绝（零 stop/send）。
        if self.store.has_review_barrier(&key)? {
            self.store.finish_priority_safe(
                actor,
                &cmd.request_id,
                PriorityEnd::BeforeStop,
                now(),
            )?;
            return Err(ZcodeError::of(codes::QUEUE_REVIEW_REQUIRED));
        }
        // F06：停止/发送前的官方队列处置核对必须与本次新鲜视图同源。手机看到的
        // 「choice + 队列项列表」若已变化/缺失/重排，绝不停止、绝不发送；处置缺失，
        // 或在非 choice+非空场景携带陈旧处置，同样拒绝。收口预留后队列项保持原样。
        let held_queue = match validated_held_queue(cmd.held_queue.as_ref(), &bound.view) {
            Ok(held) => held,
            Err(error) => {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStopFailure {
                        code: error.code.clone(),
                    },
                    now(),
                )?;
                return Err(error);
            }
        };
        // 记录动作前官方队列身份（known + 有序 ID + 处置）：既用于停止端口的最终
        // 写帧前复核，也用于停止成功后的发送前复核；暂停状态不参与比较。
        let expected_queue = PriorityQueueExpectation::capture(&bound.view, held_queue.clone());
        // F02：确认停止与空闲直发必须分开校验。请求一旦携带绑定回合的停止确认证据
        // （confirm_stop 或 expected_execution_id），就必须在**本次新鲜视图**里找到
        // 同一个唯一 primaryTurn；否则不发 stop、不发 send，释放/收口预留后如实报错。
        // 只有 confirm_stop=false 且 expected_execution_id=None 才允许空闲直发。
        let stop_requested = cmd.confirm_stop || cmd.expected_execution_id.is_some();
        if stop_requested {
            // 与手动停止路径（`authorize_stop` / `running_primary_turn`）同口径：
            // 只允许把**唯一 primaryTurn** 当作插队的终止目标；子工作/其他 kind
            // 即使 id 匹配也不得标记 stop_claimed（绝不猜停别的执行）。
            // 错误码按「目标已变化 / 目标不唯一」如实区分，均为既有冻结码。
            let target_error = match (&cmd.expected_execution_id, cmd.confirm_stop) {
                (Some(id), true)
                    if works.len() == 1
                        && works[0].kind == "primaryTurn"
                        && works[0].foreground_execution_id.as_ref() == Some(id) =>
                {
                    None
                }
                (Some(_), true) if works.is_empty() => Some(codes::STOP_TARGET_CHANGED),
                (Some(_), true) if works.len() == 1 && works[0].kind == "primaryTurn" => {
                    // 打开弹框时绑定的执行已结束、当前唯一回合已换成另一个执行。
                    Some(codes::STOP_TARGET_CHANGED)
                }
                (Some(_), true) => Some(codes::TARGET_AMBIGUOUS),
                // 缺 expected id（confirm_stop 与 expected 必须成对）或 confirm_stop=false
                // 却携带 expected：请求本身不自洽，按既有 invalid_action 拒绝。
                _ => Some(codes::INVALID_ACTION),
            };
            if let Some(code) = target_error {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStopFailure {
                        code: code.to_owned(),
                    },
                    now(),
                )?;
                return Err(ZcodeError::of(code));
            }
            let expected = cmd
                .expected_execution_id
                .as_ref()
                .expect("stop confirmation always carries expected_execution_id");
            if tokio::time::Instant::now() >= deadline {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStop,
                    now(),
                )?;
                return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
            }
            match self.store.mark_stop_claimed(
                actor,
                &cmd.request_id,
                bound.target.generation,
                expected,
            ) {
                Ok(true) => {}
                Ok(false) => return Ok(owner.operation),
                Err(error) => {
                    // 未调用停止端口；仅当事务确实未认领时才能安全释放。
                    let _ = self.store.finish_priority_safe(
                        actor,
                        &cmd.request_id,
                        PriorityEnd::BeforeStopFailure {
                            code: error.code.clone(),
                        },
                        now(),
                    );
                    return Err(error);
                }
            }
            let ctx = ActionContext {
                action_id: owner.stop_action_id,
                device_id: actor.device_id.clone(),
                device_name: actor.device_name.clone(),
            };
            #[cfg(test)]
            if let Some(hook) = self.before_priority_port.lock().unwrap().as_ref() {
                hook("stop");
            }
            let attachment_error = match self.store.attachments_valid(
                &key,
                Some(&cmd.item_id),
                &bound.target.workspace_path,
            ) {
                Ok(true) => None,
                Ok(false) => Some(codes::ATTACHMENT_MISSING.to_owned()),
                Err(error) => Some(error.code),
            };
            if let Some(code) = attachment_error {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::StopBeforeWriteFailure {
                        action_id: ctx.action_id.clone(),
                        generation: bound.target.generation,
                        code,
                    },
                    now(),
                )?;
                return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
            }
            if tokio::time::Instant::now() >= deadline {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::StopBeforeWrite {
                        action_id: ctx.action_id.clone(),
                        generation: bound.target.generation,
                    },
                    now(),
                )?;
                return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
            }
            let receipt = match self
                .host
                .stop_priority(
                    &ctx,
                    &bound.target,
                    expected,
                    &expected_queue,
                    // C01d：预算一路带到写帧边界；detached worker 超时后不得再写。
                    deadline,
                )
                .await
            {
                Ok(r) => r,
                Err(super::super::command::PreparedDispatchError::BeforeWrite(error)) => {
                    self.store.finish_priority_safe(
                        actor,
                        &cmd.request_id,
                        PriorityEnd::StopBeforeWriteFailure {
                            action_id: ctx.action_id.clone(),
                            generation: bound.target.generation,
                            code: error.code,
                        },
                        now(),
                    )?;
                    return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
                }
                Err(super::super::command::PreparedDispatchError::MayHaveWritten(error)) => {
                    self.store.mark_priority_unknown_with_failure(
                        actor,
                        &cmd.request_id,
                        Some(super::types::StopFailure {
                            phase: "may_have_written".into(),
                            code: error.code,
                        }),
                        now(),
                    )?;
                    return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
                }
            };
            if matches!(
                receipt.state,
                ActionState::Rejected | ActionState::Noop | ActionState::SendFailed
            ) {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::StopRejected(receipt),
                    now(),
                )?;
                return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
            }
            if receipt.state != ActionState::Confirmed
                || receipt.action_id != ctx.action_id
                || receipt.session_id != key.session_id
                || receipt.generation != bound.target.generation
            {
                self.store
                    .mark_priority_unknown(actor, &cmd.request_id, now())?;
                return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
            }
            self.store
                .clear_previous_turn_priority_stop(&key, expected)?;
        } else {
            // 空闲直发的**唯一**入口：confirm_stop=false 且 expected_execution_id=None。
            // 有活动工作 → 与既有口径一致按 invalid_action 拒绝；无活动工作但存在
            // 未核对派发屏障 → 不发送，收口为失败（既有 noop 语义）。
            if !works.is_empty() {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStop,
                    now(),
                )?;
                return Err(ZcodeError::of(codes::INVALID_ACTION));
            }
            if self.store.has_delivery_barrier(&key)? {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStop,
                    now(),
                )?;
                return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
            }
        }
        let after = self
            .host
            .read(&key, std::time::Duration::from_secs(2))
            .await;
        let fresh = self
            .host
            .refresh_target(&key, std::time::Duration::from_secs(2))
            .await;
        let valid = match (after, fresh) {
            (Ok(v), Ok(t)) => {
                let valid = v.target == bound.target
                    && t == bound.target
                    && v.view.generation == bound.target.generation
                    && v.view.ready
                    && v.view.pending.is_empty()
                    && v.view.capabilities.send.enabled
                    && v.view
                        .control
                        .as_ref()
                        .is_some_and(|c| c.active_works.is_empty())
                    // F06：停止成功后、发送前必须用同一目标的新鲜视图再核对队列
                    // 身份（known + 有序 ID）与处置资格；即使两次都不要求 held_queue，
                    // 只要队列条目序列变化也不得发送（下方收口为 unknown 或既有非
                    // 完成态，绝不冒充 completed）。暂停状态不参与比较。
                    && expected_queue.matches(&v.view);
                if valid {
                    self.observe_bound(&key, &v)?;
                }
                valid
            }
            _ => false,
        };
        let valid = valid && !self.store.has_delivery_barrier(&key)?;
        if !valid
            || tokio::time::Instant::now() >= deadline
            || self.stopped.load(Ordering::SeqCst)
            || self.gate.shutting_down()
            || !self.gate.remote_enabled()
            || !self.gate.device_valid(&actor.device_id)
        {
            if works.is_empty() {
                self.store.finish_priority_safe(
                    actor,
                    &cmd.request_id,
                    PriorityEnd::BeforeStop,
                    now(),
                )?;
            } else {
                self.store
                    .mark_priority_unknown(actor, &cmd.request_id, now())?;
            }
            return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
        }
        let item = ItemCommand {
            request_id: cmd.request_id.clone(),
            item_id: cmd.item_id.clone(),
            expected_version: cmd.expected_version,
        };
        let claim = match self
            .store
            .claim_item(actor, &item, &bound.target, &cmd.request_id, now())
        {
            Ok(claim) => claim,
            Err(error) => {
                if works.is_empty() {
                    let _ = self.store.finish_priority_safe(
                        actor,
                        &cmd.request_id,
                        PriorityEnd::BeforeStop,
                        now(),
                    );
                } else {
                    let _ = self
                        .store
                        .mark_priority_unknown(actor, &cmd.request_id, now());
                }
                return Err(error);
            }
        };
        #[cfg(test)]
        let _ = self.queue_events.send(key.session_id.clone());
        self.host.publish_queue_change(&key.session_id);
        #[cfg(test)]
        if let Some(hook) = self.before_priority_port.lock().unwrap().as_ref() {
            hook("send");
        }
        let attachment_error = match self.store.attachments_valid(
            &key,
            Some(&claim.item_id),
            &claim.target.workspace_path,
        ) {
            Ok(true) => None,
            Ok(false) => Some("attachment_missing".to_owned()),
            Err(error) => Some(error.code),
        };
        let send_blocked_by_gate = tokio::time::Instant::now() >= deadline
            || self.stopped.load(Ordering::SeqCst)
            || self.gate.shutting_down()
            || !self.gate.remote_enabled()
            || !self.gate.device_valid(&actor.device_id);
        // 停已确认后，任何「未尝试发送」的终态（附件失效、超时、网关关闭）都不能
        // 按普通 SendFailed 清掉优先请求屏障：回合已经停了，发送意图必须留人工核对。
        if stop_requested {
            if let Some(code) = attachment_error
                .clone()
                .or_else(|| send_blocked_by_gate.then(|| codes::NOT_READY.to_owned()))
            {
                self.store.mark_priority_send_unwritten_unknown(
                    &claim,
                    Some(super::types::StopFailure {
                        phase: "before_write".into(),
                        code,
                    }),
                    now(),
                )?;
                return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
            }
        }
        let receipt = if attachment_error.is_some() || send_blocked_by_gate {
            ActionReceipt {
                action_id: claim.ctx.action_id.clone(),
                session_id: claim.target.session_id.clone(),
                generation: claim.target.generation,
                state: ActionState::SendFailed,
                reason_code: Some(attachment_error.unwrap_or_else(|| codes::NOT_READY.to_owned())),
                send_admission: None,
            }
        } else {
            match self
                .host
                .send_prepared_priority(
                    &claim.ctx,
                    &claim.target,
                    &claim.prepared,
                    held_queue.as_ref(),
                    &expected_queue,
                    // 是否真的停过与守发送写帧边界的预算。
                    (stop_requested, deadline),
                )
                .await
            {
                Ok(r) => r,
                // F06 轮 2：命令层在 reserve/发送信封前复核队列身份并拒绝（确证
                // 零帧）。**只要本次事务真的停过**，任何写前拒绝（队列身份变化、
                // 回合/交互漂移导致的 not_ready 等）都按「已停止、消息未发」落
                // unknown（需人工核对），本地项原子放回 queued；绝不冒充
                // failed/completed，也不能让普通失败路径清掉 priority_request 屏障。
                // 空闲直发没有停止动作，仍走既有 SendFailed/failed 收口（那条
                // unknown 没有 stop_reviewed 闭环，不能制造无出口的 barrier）。
                Err(super::super::command::PreparedDispatchError::BeforeWrite(error))
                    if stop_requested =>
                {
                    self.store.mark_priority_send_unwritten_unknown(
                        &claim,
                        Some(super::types::StopFailure {
                            phase: "before_write".into(),
                            code: error.code,
                        }),
                        now(),
                    )?;
                    return Ok(self.store.operation(actor, &cmd.request_id)?.unwrap());
                }
                Err(error) => {
                    let (state, reason) = match error {
                        super::super::command::PreparedDispatchError::BeforeWrite(e) => {
                            (ActionState::SendFailed, e.code)
                        }
                        super::super::command::PreparedDispatchError::MayHaveWritten(e) => {
                            (ActionState::Unknown, e.code)
                        }
                    };
                    ActionReceipt {
                        action_id: claim.ctx.action_id.clone(),
                        session_id: claim.target.session_id.clone(),
                        generation: claim.target.generation,
                        state,
                        reason_code: Some(reason),
                        send_admission: None,
                    }
                }
            }
        };
        self.store.settle_dispatch(&claim, &receipt, now())?;
        Ok(self.store.operation(actor, &cmd.request_id)?.unwrap())
    }
    pub(crate) async fn stop_current(
        self: &Arc<Self>,
        actor: &super::types::QueueActor,
        key: &TargetKey,
        request_id: &str,
        execution: &str,
    ) -> ZResult<super::types::QueueOperationView> {
        let worker = self.clone();
        let actor = actor.clone();
        let key = key.clone();
        let request = request_id.to_owned();
        let execution = execution.to_owned();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        let actor_for_task = actor.clone();
        let request_for_task = request.clone();
        let mut task = tokio::spawn(async move {
            worker
                .stop_current_inner(
                    &actor_for_task,
                    &key,
                    &request_for_task,
                    &execution,
                    deadline,
                )
                .await
        });
        match tokio::time::timeout_at(deadline, &mut task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(super::super::types::ZcodeError::of(
                super::super::types::codes::NOT_READY,
            )),
            Err(_) => self.store.operation(&actor, &request)?.ok_or_else(|| {
                super::super::types::ZcodeError::of(super::super::types::codes::NOT_READY)
            }),
        }
    }
    async fn stop_current_inner(
        &self,
        actor: &super::types::QueueActor,
        key: &TargetKey,
        request_id: &str,
        execution: &str,
        deadline: tokio::time::Instant,
    ) -> ZResult<super::types::QueueOperationView> {
        use super::super::types::{codes, ActionContext, ActionState, ZcodeError};
        use super::types::QueueOperationState;
        let lock = self.host.session_lock(key);
        let _guard = lock.lock().await;
        if tokio::time::Instant::now() >= deadline {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        let now = chrono::Utc::now().timestamp_millis();
        let (operation, owner, action_id) = self
            .store
            .begin_stop(actor, key, request_id, execution, now)?;
        let _event_guard = QueueEventGuard {
            #[cfg(test)]
            sender: self.queue_events.clone(),
            host: self.host.clone(),
            session_id: key.session_id.clone(),
        };
        #[cfg(test)]
        let _ = self.queue_events.send(key.session_id.clone());
        self.host.publish_queue_change(&key.session_id);
        if !owner {
            if operation.state == QueueOperationState::InFlight {
                let failure = self
                    .manual_claim_failures
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(request_id)
                    .cloned();
                if self
                    .store
                    .finish_unclaimed_manual_stop(actor, request_id, failure.as_ref())?
                {
                    self.manual_claim_failures
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(request_id);
                    return Ok(self.store.operation(actor, request_id)?.unwrap());
                }
            }
            return Ok(operation);
        }
        let preflight = async {
            if self.stopped.load(Ordering::SeqCst)
                || self.gate.shutting_down()
                || !self.gate.remote_enabled()
                || !self.gate.device_valid(&actor.device_id)
            {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            let bound = self
                .host
                .read(key, std::time::Duration::from_secs(2))
                .await?;
            let fresh = self
                .host
                .refresh_target(key, std::time::Duration::from_secs(2))
                .await?;
            if fresh != bound.target
                || !bound.view.ready
                || bound.view.control.as_ref().is_none_or(|c| {
                    !c.active_works.iter().any(|w| {
                        w.kind == "primaryTurn"
                            && w.foreground_execution_id.as_deref() == Some(execution)
                    })
                })
            {
                return Err(ZcodeError::of(codes::INVALID_ACTION));
            }
            Ok(bound)
        }
        .await;
        let bound = match preflight {
            Ok(v) => v,
            Err(e) => {
                self.store.finish_manual_stop_with_failure(
                    actor,
                    request_id,
                    QueueOperationState::Failed,
                    None,
                    Some(super::types::StopFailure {
                        phase: "before_write".into(),
                        code: e.code.clone(),
                    }),
                )?;
                return Err(e);
            }
        };
        if tokio::time::Instant::now() >= deadline {
            self.store
                .finish_manual_stop(actor, request_id, QueueOperationState::Failed, None)?;
            return Ok(self.store.operation(actor, request_id)?.unwrap());
        }
        if let Err(error) = self
            .store
            .claim_manual_stop(actor, request_id, bound.target.generation)
        {
            let failure = super::types::StopFailure {
                phase: "before_write".into(),
                code: error.code.clone(),
            };
            self.remember_manual_claim_failure(request_id, failure.clone());
            if self
                .store
                .finish_unclaimed_manual_stop(actor, request_id, Some(&failure))
                .unwrap_or(false)
            {
                self.manual_claim_failures
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(request_id);
            }
            return Err(error);
        }
        if tokio::time::Instant::now() >= deadline {
            self.store
                .finish_manual_stop(actor, request_id, QueueOperationState::Failed, None)?;
            return Ok(self.store.operation(actor, request_id)?.unwrap());
        }
        let ctx = ActionContext {
            action_id,
            device_id: actor.device_id.clone(),
            device_name: actor.device_name.clone(),
        };
        let result = self.host.stop(&ctx, &bound.target, execution).await;
        let (state, receipt, failure) = match result {
            Err(super::super::command::PreparedDispatchError::BeforeWrite(error)) => (
                QueueOperationState::Failed,
                None,
                Some(super::types::StopFailure {
                    phase: "before_write".into(),
                    code: error.code,
                }),
            ),
            Err(super::super::command::PreparedDispatchError::MayHaveWritten(error)) => (
                QueueOperationState::Unknown,
                None,
                Some(super::types::StopFailure {
                    phase: "may_have_written".into(),
                    code: error.code,
                }),
            ),
            Ok(r)
                if r.action_id != ctx.action_id
                    || r.session_id != key.session_id
                    || r.generation != bound.target.generation =>
            {
                (QueueOperationState::Unknown, None, None)
            }
            Ok(r) => {
                let state = match r.state {
                    ActionState::Confirmed => QueueOperationState::Completed,
                    ActionState::Rejected | ActionState::Noop | ActionState::SendFailed => {
                        QueueOperationState::Failed
                    }
                    _ => QueueOperationState::Unknown,
                };
                (state, Some(r), None)
            }
        };
        self.store.finish_manual_stop_with_failure(
            actor,
            request_id,
            state,
            receipt.as_ref(),
            failure,
        )?;
        Ok(self.store.operation(actor, request_id)?.unwrap())
    }
    pub(crate) fn pending_priority_recovery(
        &self,
        actor: &super::types::QueueActor,
        key: &TargetKey,
    ) -> ZResult<Vec<super::types::PriorityRecovery>> {
        Ok(self
            .store
            .pending_priority_recovery()?
            .into_iter()
            .filter(|r| r.device_id == actor.device_id && r.session_id == key.session_id)
            .collect())
    }
    pub(crate) async fn acknowledge_priority_unknown(
        &self,
        actor: &super::types::QueueActor,
        key: &TargetKey,
        request_id: &str,
    ) -> ZResult<()> {
        let lock = self.host.session_lock(key);
        let _guard = lock.lock().await;
        if self.store.priority_key(actor, request_id)?.session_id != key.session_id {
            return Err(super::super::types::ZcodeError::of(
                super::super::types::codes::NO_SESSION,
            ));
        }
        self.store.acknowledge_priority_unknown(
            actor,
            request_id,
            chrono::Utc::now().timestamp_millis(),
        )
    }
    pub(crate) async fn acknowledge_dispatched_unknown(
        &self,
        actor: &super::types::QueueActor,
        key: &TargetKey,
        action_id: &str,
        request_id: &str,
    ) -> ZResult<()> {
        let lock = self.host.session_lock(key);
        let _guard = lock.lock().await;
        self.store.acknowledge_dispatched_unknown(
            actor,
            key,
            action_id,
            request_id,
            chrono::Utc::now().timestamp_millis(),
        )
    }
    pub(crate) async fn acknowledge_manual_stop_unknown(
        &self,
        actor: &super::types::QueueActor,
        key: &TargetKey,
        stop_request: &str,
        review_request: &str,
    ) -> ZResult<()> {
        let lock = self.host.session_lock(key);
        let _guard = lock.lock().await;
        self.store.acknowledge_manual_stop_unknown(
            actor,
            key,
            stop_request,
            review_request,
            chrono::Utc::now().timestamp_millis(),
        )
    }
    pub(crate) async fn acknowledge_unconfirmed(
        &self,
        actor: &super::types::QueueActor,
        key: &TargetKey,
        action_id: &str,
        request_id: &str,
    ) -> ZResult<()> {
        let lock = self.host.session_lock(key);
        let _guard = lock.lock().await;
        self.store.acknowledge_unconfirmed(
            actor,
            key,
            action_id,
            request_id,
            chrono::Utc::now().timestamp_millis(),
        )
    }
    pub(crate) async fn resume(
        &self,
        actor: &super::types::QueueActor,
        key: &TargetKey,
        request_id: &str,
        version: u64,
    ) -> ZResult<super::types::LocalQueueView> {
        let lock = self.host.session_lock(key);
        let _guard = lock.lock().await;
        let view = self.store.resume(actor, key, request_id, version)?;
        self.notify(key);
        Ok(view)
    }
    pub(crate) async fn enqueue(&self, cmd: EnqueueCommand) -> ZResult<EnqueueReceipt> {
        let key = TargetKey {
            session_id: cmd.session_id.clone(),
        };
        let lock = self.host.session_lock(&key);
        let _guard = lock.lock().await;
        let snapshot = self.enqueue_snapshot_for(&key).await;
        let predecessor = Self::predecessor_evidence(snapshot.as_ref());
        let result = self.store.enqueue_with_predecessor(
            &cmd,
            chrono::Utc::now().timestamp_millis(),
            &predecessor,
        );
        if result.is_ok() {
            self.notify(&key);
        }
        result
    }

    /// **D24 入队快照的唯一来源**：先用宿主已发布的当前视图；没有可用视图时
    /// 尝试一次新鲜读取（读失败 = 无可信快照）。
    ///
    /// 不能「读不到就当空闲」：入队与队列项/版本/前序证据同事务提交，分类错一次
    /// 就会把无证消息写成可自动出站。新鲜读取也覆盖「手机直接入队、宿主侧尚未
    /// 被本进程跟踪」的正常路径。
    async fn enqueue_snapshot_for(
        &self,
        key: &TargetKey,
    ) -> Option<super::super::types::SessionView> {
        if let Some(view) = self.host.enqueue_snapshot(key) {
            if view.session_id == key.session_id && view.ready && view.revision.is_some() {
                return Some(view);
            }
        }
        match self.host.read(key, std::time::Duration::from_secs(2)).await {
            Ok(bound)
                if bound.target.session_id == key.session_id
                    && bound.view.session_id == key.session_id
                    && bound.view.ready
                    && bound.view.revision.is_some() =>
            {
                Some(bound.view)
            }
            _ => None,
        }
    }

    /// 入队时的前序分类（`PredecessorEvidence` 的三类 + 不可归因细分）。
    ///
    /// - **已证无前序**（`None`）：就绪、当前代际、宿主显式宣告空闲、无未决交互；
    /// - **已绑定原前序**（`Actual`）：活动工作恰一条且带 `sourceCommandId`；
    /// - **未知**（`Unknown`）：无可信快照 / 有未决交互 / 活动工作多于一条或缺少
    ///   归因键。未知必须持久阻塞，等原回合的自然成功或人工核对。
    fn predecessor_evidence(
        view: Option<&super::super::types::SessionView>,
    ) -> PredecessorEvidence {
        let Some(view) = view else {
            return PredecessorEvidence::Unknown {
                reason: "no_trusted_snapshot".into(),
            };
        };
        match &view.control {
            Some(control) if control.active_works.len() == 1 => {
                let observations = Self::session_observations(view);
                match observations
                    .iter()
                    .find(|observation| !observation.terminal)
                {
                    Some(observation) => PredecessorEvidence::Actual(observation.clone()),
                    None => PredecessorEvidence::Unknown {
                        reason: "unattributed_active".into(),
                    },
                }
            }
            Some(control) if control.active_works.is_empty() && view.pending.is_empty() => {
                PredecessorEvidence::None
            }
            Some(control) if control.active_works.is_empty() => PredecessorEvidence::Unknown {
                reason: "pending_interaction".into(),
            },
            _ => PredecessorEvidence::Unknown {
                reason: "unattributed_session".into(),
            },
        }
    }
    fn session_observations(
        view: &super::super::types::SessionView,
    ) -> Vec<super::types::ExecutionObservation> {
        use super::types::ExecutionObservation;
        let Some(revision) = view.revision.filter(|_| view.ready) else {
            return Vec::new();
        };
        let mut observations = Vec::new();
        if let Some(control) = &view.control {
            for work in &control.active_works {
                if let Some(input_id) = &work.source_command_id {
                    observations.push(ExecutionObservation {
                        input_id: input_id.clone(),
                        execution_id: work.foreground_execution_id.clone(),
                        terminal: false,
                        revision,
                        generation: view.generation,
                        result_type: None,
                    });
                }
            }
        }
        if let Some(terminal) = &view.execution_terminal {
            if terminal.revision == revision {
                observations.push(ExecutionObservation {
                    input_id: terminal.input_id.clone(),
                    execution_id: None,
                    terminal: true,
                    revision,
                    generation: view.generation,
                    result_type: Some(terminal.result_type.clone()),
                });
            }
        }
        observations
    }
    pub(crate) fn request_connection_ready(self: &Arc<Self>) {
        self.activation_force_requests
            .fetch_add(1, Ordering::SeqCst);
        self.activation_wake.notify_one();
        let service = self.clone();
        tokio::spawn(async move {
            service.on_connected().await;
        });
    }
    pub(crate) async fn on_connected(&self) {
        #[cfg(test)]
        self.activation_invocations.fetch_add(1, Ordering::SeqCst);
        let request = self.activation_requests.fetch_add(1, Ordering::SeqCst) + 1;
        self.activation_wake.notify_one();
        let Ok(mut guard) = self.activation_lock.try_lock() else {
            return;
        };
        if self.activation_processed.load(Ordering::SeqCst) >= request {
            return;
        }
        let mut activated = std::collections::BTreeSet::new();
        let mut epoch = self.host.activation_epoch();
        let mut seen_force = self.activation_force_requests.load(Ordering::SeqCst);
        let mut seen_request = request;
        let mut delay = std::time::Duration::from_millis(100);
        loop {
            if self.stopped.load(Ordering::SeqCst)
                || self.gate.shutting_down()
                || !self.gate.remote_enabled()
            {
                return;
            }
            let current_request = self.activation_requests.load(Ordering::SeqCst);
            let current_epoch = self.host.activation_epoch();
            let current_force = self.activation_force_requests.load(Ordering::SeqCst);
            if current_epoch != epoch
                || current_force != seen_force
                || (current_epoch.is_none() && current_request != seen_request)
            {
                activated.clear();
                epoch = current_epoch;
                delay = std::time::Duration::from_millis(100);
            }
            seen_force = current_force;
            seen_request = current_request;
            let mut retry = false;
            match self.store.pending_targets() {
                Ok(keys) => {
                    for key in keys {
                        if self.stopped.load(Ordering::SeqCst)
                            || self.gate.shutting_down()
                            || !self.gate.remote_enabled()
                        {
                            return;
                        }
                        if activated.contains(&key.session_id) {
                            continue;
                        }
                        let before = self.host.activation_epoch();
                        let result = self
                            .host
                            .activate(&key, std::time::Duration::from_secs(2))
                            .await;
                        if self.host.activation_epoch() != before {
                            activated.clear();
                            epoch = self.host.activation_epoch();
                            retry = true;
                            break;
                        }
                        match result {
                            Ok(()) => {
                                activated.insert(key.session_id);
                            }
                            Err(error)
                                if error.is(super::super::types::codes::NO_SESSION)
                                    || error.is(super::super::types::codes::TARGET_AMBIGUOUS) =>
                            {
                                let _ = self.store.pause_target_mismatch(
                                    &key,
                                    chrono::Utc::now().timestamp_millis(),
                                );
                                activated.insert(key.session_id);
                            }
                            Err(_) => retry = true,
                        }
                    }
                }
                Err(_) => retry = true,
            }
            self.wake.notify_one();
            self.cleanup_wake.notify_one();
            if !retry {
                self.activation_processed
                    .store(current_request, Ordering::SeqCst);
                if self.activation_requests.load(Ordering::SeqCst) != current_request {
                    continue;
                }
                drop(guard);
                if self.activation_requests.load(Ordering::SeqCst) != current_request {
                    match self.activation_lock.try_lock() {
                        Ok(next) => {
                            guard = next;
                            continue;
                        }
                        Err(_) => return,
                    }
                }
                return;
            }
            tokio::select! {
                _ = self.activation_wake.notified() => {},
                _ = tokio::time::sleep(delay) => {},
            }
            delay = delay
                .saturating_mul(2)
                .min(std::time::Duration::from_secs(5));
        }
    }
    pub(crate) fn on_session(&self, view: &super::super::types::SessionView) {
        let observations = Self::session_observations(view);
        let key = TargetKey {
            session_id: view.session_id.clone(),
        };
        // 活动前序必须在通知 worker 前落库：若进程在回合运行中重启，下一份
        // 空闲快照不能把“丢失的终态”误判为成功。这里只存最小关联事实。
        for observation in &observations {
            if let Err(error) = self.store.observe_previous_turn(&key, observation) {
                log::warn!("zcode previous-turn observation failed: {}", error.code);
            }
        }
        // 宿主本地回合没有 accepted 行可供 observe_bound 对位；idle 帧必须在
        // 通知入口就结算“活动前序消失但无终态”，否则重启后的首次 flush 会放行。
        if view.ready
            && view
                .control
                .as_ref()
                .is_some_and(|control| control.active_works.is_empty())
        {
            if let Some(revision) = view.revision {
                if let Err(error) =
                    self.store
                        .settle_previous_turn_missing(&key, view.generation, revision, true)
                {
                    log::warn!("zcode previous-turn idle settlement failed: {}", error.code);
                }
            }
        }
        if !observations.is_empty() {
            let mut pending = self.observations.lock().unwrap_or_else(|e| e.into_inner());
            if pending.len() < 256 || pending.contains_key(&view.session_id) {
                let items = pending.entry(view.session_id.clone()).or_default();
                for observation in observations {
                    if let Some(existing) = items.iter_mut().find(|item| {
                        item.generation == observation.generation
                            && item.input_id == observation.input_id
                    }) {
                        if observation.revision > existing.revision
                            || (observation.revision == existing.revision
                                && existing.terminal
                                && !observation.terminal)
                        {
                            *existing = observation;
                        }
                    } else if items.len() < 256 {
                        items.push(observation);
                    }
                }
            }
        }
        self.notify(&TargetKey {
            session_id: view.session_id.clone(),
        });
    }
    fn observe_bound(
        &self,
        key: &TargetKey,
        bound: &super::host::BoundQueueSession,
    ) -> ZResult<()> {
        if !bound.view.ready
            || bound.target.session_id != key.session_id
            || bound.view.session_id != key.session_id
            || bound.view.generation != bound.target.generation
        {
            return Ok(());
        }
        let Some(revision) = bound.view.revision else {
            return Ok(());
        };
        let mut observations = {
            let mut pending = self.observations.lock().unwrap_or_else(|e| e.into_inner());
            let items = pending.entry(key.session_id.clone()).or_default();
            let mut eligible = Vec::new();
            items.retain(|item| {
                if item.generation != bound.target.generation {
                    return false;
                }
                if item.revision <= revision {
                    eligible.push(item.clone());
                    false
                } else {
                    true
                }
            });
            if items.is_empty() {
                pending.remove(&key.session_id);
            }
            eligible
        };
        observations.extend(Self::session_observations(&bound.view));
        // 先按时间顺序消费 active/terminal，再做本地 accepted 屏障对位；BTreeMap
        // 每个 input 只留最新事实，若先压缩会丢掉“先前确有该宿主回合”的证据。
        for observation in &observations {
            self.store.observe_previous_turn(key, observation)?;
        }
        // 宿主本地回合没有 accepted 行可供目标匹配；必须先消费它的终态和
        // idle 缺失，再做本地 accepted 的目标复核，不能在这里提前放行。
        if self.store.settle_previous_turn_missing(
            key,
            bound.target.generation,
            revision,
            bound
                .view
                .control
                .as_ref()
                .is_some_and(|control| control.active_works.is_empty()),
        )? {
            self.wake.notify_one();
        }
        if !self.store.matches_execution_target(key, &bound.target)? {
            self.store.mark_changed_execution_target(
                key,
                &bound.target,
                chrono::Utc::now().timestamp_millis(),
            )?;
            self.observations
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key.session_id);
            return Ok(());
        }
        let mut latest =
            std::collections::BTreeMap::<String, super::types::ExecutionObservation>::new();
        for observation in observations {
            match latest.entry(observation.input_id.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(observation);
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    let existing = entry.get();
                    if observation.revision > existing.revision
                        || (observation.revision == existing.revision
                            && existing.terminal
                            && !observation.terminal)
                    {
                        entry.insert(observation);
                    }
                }
            }
        }
        for observation in latest.values() {
            if self.store.observe_execution(key, observation)? {
                self.wake.notify_one();
            }
        }
        Ok(())
    }
    #[cfg(test)]
    pub(crate) async fn flush_one(&self, key: &TargetKey) -> ZResult<()> {
        self.flush_one_inner(key)
            .await
            .map_err(FlushFailure::into_error)
    }
    async fn flush_one_inner(&self, key: &TargetKey) -> Result<(), FlushFailure> {
        let lock = self.host.session_lock(key);
        let _guard = lock.lock().await;
        if self.stopped.load(Ordering::SeqCst)
            || !self.gate.remote_enabled()
            || self.gate.shutting_down()
        {
            return Ok(());
        }
        let Some(device) = self.store.head_device(key)? else {
            return Ok(());
        };
        if !self.gate.device_valid(&device) {
            return Ok(());
        }
        let bound = self
            .host
            .read(key, std::time::Duration::from_secs(2))
            .await
            .map_err(preflight_failure)?;
        let v = &bound.view;
        if !v.ready {
            return Err(FlushFailure::Preflight(
                super::super::types::ZcodeError::of(super::super::types::codes::NOT_READY),
            ));
        }
        if v.session_id != key.session_id || v.generation != bound.target.generation || !v.ready {
            return Ok(());
        }
        // C02：宿主 A 在**首次入队时已在运行**——必须在任何早退之前把前序观察
        // 持久化。否则 flush 在下面的空闲/队列前置直接返回，等 A 结束后到来的
        // 任意 success 都会被误当成放行 B 的证据（旧结果/宿主本地新回合替 A）。
        //
        // C-3：idle 不是可归因终态。这里**不再**因 `active_works` 为空就释放
        // 未归因前序；只有当新鲜视图携带**可归因自然成功**终态（同一代际、
        // `terminal.revision == view.revision`、`result_type = success`）时，
        // 才交由 `release_unattributed_on_attributable_success` 放开闸门，
        // 且必须发生在 `observe_bound` 之前——`observe_previous_turn` 的 success
        // 分支会先清空 `previous_turn_active`，之后再按可见前序判定就无法归因。
        if v.ready {
            if let Some(terminal) = v.execution_terminal.as_ref().filter(|terminal| {
                v.revision == Some(terminal.revision)
                    && super::store::is_natural_success(Some(terminal.result_type.as_str()))
            }) {
                self.store.release_unattributed_on_attributable_success(
                    key,
                    &terminal.input_id,
                    v.generation,
                    terminal.revision,
                )?;
            }
        }
        self.observe_bound(key, &bound)?;
        if !v.capabilities.send.enabled
            || !v.pending.is_empty()
            || v.control
                .as_ref()
                .is_none_or(|c| !c.active_works.is_empty())
            || !v.queue.known
            || v.queue.paused != Some(false)
            || !v.queue.items.is_empty()
        {
            return Ok(());
        }
        let fresh_target = match self
            .host
            .refresh_target(key, std::time::Duration::from_secs(2))
            .await
        {
            Ok(target) => target,
            Err(error)
                if error.is(super::super::types::codes::NO_SESSION)
                    || error.is(super::super::types::codes::TARGET_AMBIGUOUS) =>
            {
                self.store
                    .mark_unprovable_execution_target(key, chrono::Utc::now().timestamp_millis())?;
                self.store
                    .pause_target_mismatch(key, chrono::Utc::now().timestamp_millis())?;
                self.observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key.session_id);
                return Ok(());
            }
            Err(error) => return Err(preflight_failure(error)),
        };
        if fresh_target != bound.target {
            self.store.mark_changed_execution_target(
                key,
                &fresh_target,
                chrono::Utc::now().timestamp_millis(),
            )?;
            self.store
                .pause_target_mismatch(key, chrono::Utc::now().timestamp_millis())?;
            self.observations
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key.session_id);
            return Ok(());
        }
        self.observe_bound(key, &bound)?;
        if !self.store.head_matches_target(key, &bound.target)? {
            self.store
                .pause_target_mismatch(key, chrono::Utc::now().timestamp_millis())?;
            return Ok(());
        }
        if !self
            .store
            .attachments_valid(key, None, &bound.target.workspace_path)?
        {
            self.store
                .pause_attachment_missing(key, chrono::Utc::now().timestamp_millis())?;
            return Ok(());
        }
        let Some(claim) =
            self.store
                .claim_next(key, &bound.target, chrono::Utc::now().timestamp_millis())?
        else {
            return Ok(());
        };
        #[cfg(test)]
        let _ = self.queue_events.send(key.session_id.clone());
        self.host.publish_queue_change(&key.session_id);
        let stopping = self.stopped.load(Ordering::SeqCst) || self.gate.shutting_down();
        let remote_enabled = self.gate.remote_enabled();
        let device_valid =
            claim.ctx.device_id == device && self.gate.device_valid(&claim.ctx.device_id);
        let attachment_error = match self.store.attachments_valid(
            key,
            Some(&claim.item_id),
            &claim.target.workspace_path,
        ) {
            Ok(true) => None,
            Ok(false) => Some("attachment_missing".to_owned()),
            Err(error) => Some(error.code),
        };
        let receipt = if !stopping && remote_enabled && device_valid && attachment_error.is_none() {
            match self
                .host
                .send_prepared(&claim.ctx, &claim.target, &claim.prepared, None)
                .await
            {
                Ok(receipt) => receipt,
                Err(error) => {
                    let (state, reason) = match error {
                        super::super::command::PreparedDispatchError::BeforeWrite(error) => {
                            (super::super::types::ActionState::SendFailed, error.code)
                        }
                        super::super::command::PreparedDispatchError::MayHaveWritten(error) => {
                            (super::super::types::ActionState::Unknown, error.code)
                        }
                    };
                    super::super::types::ActionReceipt {
                        action_id: claim.ctx.action_id.clone(),
                        session_id: claim.target.session_id.clone(),
                        generation: claim.target.generation,
                        state,
                        reason_code: Some(reason),
                        send_admission: None,
                    }
                }
            }
        } else {
            super::super::types::ActionReceipt {
                action_id: claim.ctx.action_id.clone(),
                session_id: claim.target.session_id.clone(),
                generation: claim.target.generation,
                state: super::super::types::ActionState::SendFailed,
                reason_code: Some(attachment_error.unwrap_or_else(|| {
                    if stopping || !remote_enabled {
                        super::super::types::codes::NOT_READY
                    } else {
                        super::super::types::codes::NO_SESSION
                    }
                    .to_owned()
                })),
                send_admission: None,
            }
        };
        self.store
            .settle_dispatch(&claim, &receipt, chrono::Utc::now().timestamp_millis())?;
        if receipt.state == super::super::types::ActionState::Accepted {
            self.wake.notify_one();
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::pairing::DeviceStore;
    use crate::services::zcode_control::{
        command::PreparedSend,
        local_queue::{
            host::BoundQueueSession,
            types::{
                ItemCommand, LocalQueueView, QueueActor, QueueDraft, QueueItemState, StopFailure,
            },
        },
        types::*,
    };
    use futures::future::BoxFuture;
    use std::{sync::Mutex, time::Duration};
    struct Fake {
        sent: Mutex<Vec<String>>,
        busy: Mutex<bool>,
        lock: Arc<tokio::sync::Mutex<()>>,
        receipts: Mutex<std::collections::BTreeMap<String, ActionReceipt>>,
        terminal_after_send: std::sync::atomic::AtomicBool,
        delivery: SendDelivery,
        changed_path_after_send: std::sync::atomic::AtomicBool,
        revision: std::sync::atomic::AtomicU64,
        bound: AtomicBool,
        refresh_calls: std::sync::atomic::AtomicUsize,
        activate_calls: std::sync::atomic::AtomicUsize,
        activate_failures: std::sync::atomic::AtomicUsize,
        identity: Option<String>,
        blocked_session: AtomicBool,
        read_calls: std::sync::atomic::AtomicUsize,
        read_failures: std::sync::atomic::AtomicUsize,
        refresh_failures: std::sync::atomic::AtomicUsize,
        send_failure: Mutex<Option<(bool, &'static str)>>,
    }
    /// 原子扣减一个 test fake 的失败许可；为 0 时返回 false。避免依赖
    /// 已被新 compiler 标记 deprecated 的 `fetch_update`。
    fn take_failure(counter: &std::sync::atomic::AtomicUsize) -> bool {
        let mut current = counter.load(Ordering::SeqCst);
        loop {
            if current == 0 {
                return false;
            }
            match counter.compare_exchange_weak(
                current,
                current - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    impl QueueHostPort for Fake {
        fn session_lock(&self, _: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.lock.clone()
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            _: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            self.read_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if take_failure(&self.read_failures) {
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                if self.blocked_session.load(Ordering::SeqCst) && key.session_id == "blocked" {
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                if !self.bound.load(Ordering::SeqCst) {
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                let mut capabilities = CapabilityView::default();
                capabilities.send.enabled = true;
                // D24：插队的降级路径 = 先终止当前回合再发所选项；fake 代表
                // 「宿主已确认可终止」的形态，具体能力门由 D23TurnHost 覆写测试。
                capabilities.interrupt.enabled = true;
                let works = if *self.busy.lock().unwrap() {
                    vec![ActiveWork {
                        source_command_id: None,
                        kind: "primaryTurn".into(),
                        foreground_execution_id: Some("A".into()),
                    }]
                } else {
                    vec![]
                };
                let sent = !self.sent.lock().unwrap().is_empty();
                let terminal = self.terminal_after_send.load(Ordering::SeqCst) && sent;
                let path = if self.changed_path_after_send.load(Ordering::SeqCst) && sent {
                    "/other"
                } else {
                    "/synthetic"
                };
                Ok(BoundQueueSession {
                    target: BoundTarget {
                        session_id: key.session_id.clone(),
                        workspace_path: path.into(),
                        workspace_identity: self.identity.clone(),
                        workspace_key: self.identity.clone().unwrap_or_else(|| path.into()),
                        generation: 1,
                        bridge_generation: None,
                        binding_lease: Some("fake-stable-bridge".into()),
                    },
                    view: SessionView {
                        session_id: key.session_id.clone(),
                        generation: 1,
                        revision: Some(if terminal {
                            2
                        } else {
                            self.revision.load(Ordering::SeqCst)
                        }),
                        ready: true,
                        pending: vec![],
                        control: Some(ControlView {
                            active_works: works,
                        }),
                        selection: None,
                        capabilities,
                        queue: QueueView {
                            unparsed_items: 0,
                            known: true,
                            paused: Some(false),
                            ..Default::default()
                        },
                        execution_terminal: if terminal {
                            Some(ExecutionTerminal {
                                input_id: "B-input".into(),
                                result_type: "success".into(),
                                revision: 2,
                            })
                        } else {
                            None
                        },
                        input_routing: None,
                    },
                })
            })
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.refresh_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if take_failure(&self.refresh_failures) {
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                Ok(self.read(key, timeout).await?.target)
            })
        }
        fn activate<'a>(
            &'a self,
            key: &'a TargetKey,
            _timeout: Duration,
        ) -> BoxFuture<'a, ZResult<()>> {
            self.activate_calls.fetch_add(1, Ordering::SeqCst);
            if self.blocked_session.load(Ordering::SeqCst) && key.session_id == "blocked" {
                return Box::pin(async { Err(ZcodeError::of(codes::NOT_READY)) });
            }
            let fail = take_failure(&self.activate_failures);
            if !fail {
                self.bound.store(true, Ordering::SeqCst);
            }
            Box::pin(async move {
                if fail {
                    Err(ZcodeError::of(codes::NOT_READY))
                } else {
                    Ok(())
                }
            })
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            _: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                if let Some((written, code)) = self.send_failure.lock().unwrap().take() {
                    if written {
                        self.sent.lock().unwrap().push(body.wire_text().into());
                    }
                    return Err(if written {
                        super::super::super::command::PreparedDispatchError::MayHaveWritten(
                            ZcodeError::of(code),
                        )
                    } else {
                        super::super::super::command::PreparedDispatchError::BeforeWrite(
                            ZcodeError::of(code),
                        )
                    });
                }
                self.sent.lock().unwrap().push(body.wire_text().into());
                Ok(ActionReceipt {
                    action_id: ctx.action_id.clone(),
                    session_id: target.session_id.clone(),
                    generation: target.generation,
                    state: ActionState::Accepted,
                    reason_code: None,
                    send_admission: Some(SendAdmission {
                        delivery: self.delivery,
                        input_id: if body.wire_text() == "A2" {
                            "A2-input".into()
                        } else {
                            "B-input".into()
                        },
                    }),
                })
            })
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                assert_eq!(execution, "A");
                assert!(*self.busy.lock().unwrap());
                *self.busy.lock().unwrap() = false;
                let receipt = ActionReceipt {
                    action_id: ctx.action_id.clone(),
                    session_id: target.session_id.clone(),
                    generation: target.generation,
                    state: ActionState::Confirmed,
                    reason_code: None,
                    send_admission: None,
                };
                self.receipts
                    .lock()
                    .unwrap()
                    .insert("stopped:A".into(), receipt.clone());
                Ok(receipt)
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            _: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            Box::pin(async move { Ok(self.receipts.lock().unwrap().get(action).cloned()) })
        }
    }
    struct Gate;
    impl QueueRuntimeGate for Gate {
        fn remote_enabled(&self) -> bool {
            true
        }
        fn device_valid(&self, _: &str) -> bool {
            true
        }
        fn shutting_down(&self) -> bool {
            false
        }
    }
    struct DisabledGate;
    impl QueueRuntimeGate for DisabledGate {
        fn remote_enabled(&self) -> bool {
            false
        }
        fn device_valid(&self, _: &str) -> bool {
            true
        }
        fn shutting_down(&self) -> bool {
            false
        }
    }
    struct RevokedGate;
    impl QueueRuntimeGate for RevokedGate {
        fn remote_enabled(&self) -> bool {
            true
        }
        fn device_valid(&self, _: &str) -> bool {
            false
        }
        fn shutting_down(&self) -> bool {
            false
        }
    }
    async fn denied_gate_sends_nothing(gate: Arc<dyn QueueRuntimeGate>) {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let svc = ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake.clone(),
            gate,
        );
        let key = TargetKey {
            session_id: "session".into(),
        };
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            },
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    struct ToggleGate(AtomicBool);
    impl QueueRuntimeGate for ToggleGate {
        fn remote_enabled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
        fn device_valid(&self, _: &str) -> bool {
            true
        }
        fn shutting_down(&self) -> bool {
            false
        }
    }
    #[tokio::test]
    async fn offline_first_enqueue_activates_on_connection_and_dispatches() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(false),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(1),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let gate = Arc::new(ToggleGate(AtomicBool::new(false)));
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            gate.clone(),
        ));
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            },
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        svc.start();
        assert!(fake.sent.lock().unwrap().is_empty());
        assert_eq!(fake.refresh_calls.load(Ordering::SeqCst), 0);
        gate.0.store(true, Ordering::SeqCst);
        svc.on_connected().await;
        assert_eq!(fake.activate_calls.load(Ordering::SeqCst), 2);
        // D24：连接激活只恢复订阅，不是前序终态证据。无证入队必须保持待发。
        let view = store
            .view(
                &QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert!(!view.auto_drain);
        assert_eq!(
            queued_evidence(&store, "session"),
            vec!["unknown:no_trusted_snapshot".to_owned()],
            "激活不得把无证入队提升为可派"
        );
        assert!(
            fake.sent.lock().unwrap().is_empty(),
            "激活本身不得写出任何消息"
        );
        // 显式人工核对后才由生产 worker 派发。
        svc.resume(
            &QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            },
            &TargetKey {
                session_id: "session".into(),
            },
            "z03-activation-review",
            view.version,
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if !fake.sent.lock().unwrap().is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("人工核对后生产 worker 必须派发");
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        svc.shutdown();
    }
    #[tokio::test]
    async fn activation_retry_stops_on_remote_close_or_shutdown() {
        for shutdown in [false, true] {
            let fake = Arc::new(Fake {
                sent: Mutex::new(vec![]),
                busy: Mutex::new(false),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                receipts: Mutex::new(std::collections::BTreeMap::new()),
                terminal_after_send: AtomicBool::new(false),
                delivery: SendDelivery::StartNow,
                changed_path_after_send: AtomicBool::new(false),
                revision: std::sync::atomic::AtomicU64::new(1),
                bound: AtomicBool::new(false),
                refresh_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_failures: std::sync::atomic::AtomicUsize::new(100),
                identity: None,
                blocked_session: AtomicBool::new(false),
                read_calls: std::sync::atomic::AtomicUsize::new(0),
                read_failures: std::sync::atomic::AtomicUsize::new(0),
                refresh_failures: std::sync::atomic::AtomicUsize::new(0),
                send_failure: Mutex::new(None),
            });
            let gate = Arc::new(ToggleGate(AtomicBool::new(true)));
            let svc = Arc::new(ZcodeQueueService::new(
                SqlLocalQueueStore::new(DeviceStore::memory()),
                fake.clone(),
                gate.clone(),
            ));
            svc.enqueue(EnqueueCommand {
                request_id: "B".into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "B".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("B".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
            let worker = svc.clone();
            let task = tokio::spawn(async move { worker.on_connected().await });
            tokio::time::timeout(Duration::from_secs(1), async {
                while fake.activate_calls.load(Ordering::SeqCst) == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            tokio::task::yield_now().await;
            assert!(
                !task.is_finished(),
                "temporary subscription failure must be retried"
            );
            if shutdown {
                svc.shutdown()
            } else {
                gate.0.store(false, Ordering::SeqCst);
                svc.wake_all();
            }
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap();
            assert!(fake.sent.lock().unwrap().is_empty());
        }
    }
    #[tokio::test]
    async fn remote_disabled_never_flushes() {
        denied_gate_sends_nothing(Arc::new(DisabledGate)).await;
    }
    #[tokio::test]
    async fn revoked_device_zero_dispatch() {
        denied_gate_sends_nothing(Arc::new(RevokedGate)).await;
    }
    #[tokio::test]
    async fn enqueue_waits_for_same_session_write_lock() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake.clone(),
            Arc::new(Gate),
        ));
        let lock = fake.lock.clone();
        let guard = lock.lock().await;
        let entered = Arc::new(tokio::sync::Notify::new());
        let ready = entered.clone();
        let copy = svc.clone();
        let mut task = tokio::spawn(async move {
            ready.notify_one();
            copy.enqueue(EnqueueCommand {
                request_id: "B".into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "B".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("B".into()).unwrap(),
                edited_from: None,
            })
            .await
        });
        entered.notified().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut task)
                .await
                .is_err(),
            "enqueue must serialize with an existing writer"
        );
        drop(guard);
        task.await.unwrap().unwrap();
    }
    #[tokio::test]
    async fn startup_and_new_snapshot_deadline_are_cleaned() {
        use super::super::types::ItemCommand;
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let now = chrono::Utc::now().timestamp_millis();
        let create = |id: &str, time: i64| {
            let receipt = store
                .enqueue(
                    &EnqueueCommand {
                        request_id: id.into(),
                        actor: actor.clone(),
                        session_id: "session".into(),
                        workspace_path: "/synthetic".into(),
                        workspace_identity: None,
                        draft: QueueDraft {
                            text: id.into(),
                            attachments: vec![],
                        },
                        prepared: PreparedSend::from_stored(id.into()).unwrap(),
                        edited_from: None,
                    },
                    time,
                )
                .unwrap();
            store
                .edit(
                    &actor,
                    &ItemCommand {
                        request_id: format!("edit-{id}"),
                        item_id: receipt.item_id,
                        expected_version: 1,
                    },
                    time,
                )
                .unwrap();
        };
        create("old", now - 86_400_001);
        let svc = Arc::new(ZcodeQueueService::new(store.clone(), fake, Arc::new(Gate)));
        svc.start_cleanup();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if store.next_edit_expiry().unwrap().is_none() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("startup must clear expired snapshot");
        create(
            "new",
            chrono::Utc::now().timestamp_millis() - 86_400_000 + 800,
        );
        assert!(store.next_edit_expiry().unwrap().is_some());
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if store.next_edit_expiry().unwrap().is_none() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("new deadline must wake cleaner");
        svc.shutdown();
    }
    #[tokio::test]
    async fn preclaim_retry_stops_on_remote_close_and_shutdown() {
        for shutdown in [false, true] {
            let fake = Arc::new(Fake {
                sent: Mutex::new(vec![]),
                busy: Mutex::new(false),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                receipts: Mutex::new(std::collections::BTreeMap::new()),
                terminal_after_send: AtomicBool::new(false),
                delivery: SendDelivery::StartNow,
                changed_path_after_send: AtomicBool::new(false),
                revision: std::sync::atomic::AtomicU64::new(1),
                bound: AtomicBool::new(true),
                refresh_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_failures: std::sync::atomic::AtomicUsize::new(0),
                identity: None,
                blocked_session: AtomicBool::new(false),
                read_calls: std::sync::atomic::AtomicUsize::new(0),
                read_failures: std::sync::atomic::AtomicUsize::new(100),
                refresh_failures: std::sync::atomic::AtomicUsize::new(0),
                send_failure: Mutex::new(None),
            });
            let gate = Arc::new(ToggleGate(AtomicBool::new(true)));
            let svc = Arc::new(ZcodeQueueService::new(
                SqlLocalQueueStore::new(DeviceStore::memory()),
                fake.clone(),
                gate.clone(),
            ));
            svc.enqueue(EnqueueCommand {
                request_id: "B".into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: "s".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "B".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("B".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
            svc.wake.notified().await;
            svc.start();
            tokio::time::timeout(Duration::from_secs(1), async {
                while fake.read_calls.load(Ordering::SeqCst) == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            if shutdown {
                svc.shutdown()
            } else {
                gate.0.store(false, Ordering::SeqCst);
                svc.wake_all();
            }
            let before = fake.read_calls.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert_eq!(fake.read_calls.load(Ordering::SeqCst), before);
            assert!(fake.sent.lock().unwrap().is_empty());
            svc.shutdown();
        }
    }
    struct ChangingGate {
        revoke: bool,
        remote_calls: std::sync::atomic::AtomicUsize,
        device_calls: std::sync::atomic::AtomicUsize,
    }
    impl QueueRuntimeGate for ChangingGate {
        fn remote_enabled(&self) -> bool {
            !(!self.revoke && self.remote_calls.fetch_add(1, Ordering::SeqCst) > 0)
        }
        fn device_valid(&self, _: &str) -> bool {
            !(self.revoke && self.device_calls.fetch_add(1, Ordering::SeqCst) > 0)
        }
        fn shutting_down(&self) -> bool {
            false
        }
    }
    #[tokio::test]
    async fn postclaim_gate_change_retains_zero_write_reason() {
        for revoke in [false, true] {
            let fake = Arc::new(Fake {
                sent: Mutex::new(vec![]),
                busy: Mutex::new(false),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                receipts: Mutex::new(std::collections::BTreeMap::new()),
                terminal_after_send: AtomicBool::new(false),
                delivery: SendDelivery::StartNow,
                changed_path_after_send: AtomicBool::new(false),
                revision: std::sync::atomic::AtomicU64::new(1),
                bound: AtomicBool::new(true),
                refresh_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_failures: std::sync::atomic::AtomicUsize::new(0),
                identity: None,
                blocked_session: AtomicBool::new(false),
                read_calls: std::sync::atomic::AtomicUsize::new(0),
                read_failures: std::sync::atomic::AtomicUsize::new(0),
                refresh_failures: std::sync::atomic::AtomicUsize::new(0),
                send_failure: Mutex::new(None),
            });
            let gate = Arc::new(ChangingGate {
                revoke,
                remote_calls: std::sync::atomic::AtomicUsize::new(0),
                device_calls: std::sync::atomic::AtomicUsize::new(0),
            });
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let svc = ZcodeQueueService::new(store.clone(), fake.clone(), gate);
            let key = TargetKey {
                session_id: "s".into(),
            };
            let actor = QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            };
            svc.enqueue(EnqueueCommand {
                request_id: "B".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "B".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("B".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
            svc.flush_one(&key).await.unwrap();
            let view = store.view(&actor, &key).unwrap();
            assert_eq!(
                view.items[0].state,
                super::super::types::QueueItemState::Queued
            );
            assert!(!view.auto_drain);
            assert_eq!(
                view.pause_reason.as_deref(),
                Some(if revoke {
                    codes::NO_SESSION
                } else {
                    codes::NOT_READY
                })
            );
            assert!(fake.sent.lock().unwrap().is_empty());
        }
    }
    #[tokio::test]
    async fn prewrite_rejection_retains_reason_but_postwrite_error_is_unknown() {
        for (written, code) in [
            (false, codes::NOT_READY),
            (false, codes::NEEDS_EVIDENCE),
            (false, codes::NO_SESSION),
            (false, codes::STALE_GENERATION),
            (true, codes::STORAGE_FAILED),
        ] {
            let fake = Arc::new(Fake {
                sent: Mutex::new(vec![]),
                busy: Mutex::new(false),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                receipts: Mutex::new(std::collections::BTreeMap::new()),
                terminal_after_send: AtomicBool::new(false),
                delivery: SendDelivery::StartNow,
                changed_path_after_send: AtomicBool::new(false),
                revision: std::sync::atomic::AtomicU64::new(1),
                bound: AtomicBool::new(true),
                refresh_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_failures: std::sync::atomic::AtomicUsize::new(0),
                identity: None,
                blocked_session: AtomicBool::new(false),
                read_calls: std::sync::atomic::AtomicUsize::new(0),
                read_failures: std::sync::atomic::AtomicUsize::new(0),
                refresh_failures: std::sync::atomic::AtomicUsize::new(0),
                send_failure: Mutex::new(Some((written, code))),
            });
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
            let key = TargetKey {
                session_id: "s".into(),
            };
            let actor = QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            };
            svc.enqueue(EnqueueCommand {
                request_id: "B".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "B".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("B".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
            svc.flush_one(&key).await.unwrap();
            let view = store.view(&actor, &key).unwrap();
            assert_eq!(
                view.items[0].state,
                if written {
                    super::super::types::QueueItemState::Unknown
                } else {
                    super::super::types::QueueItemState::Queued
                }
            );
            assert!(!view.auto_drain);
            assert_eq!(
                view.pause_reason.as_deref(),
                Some(if written { "unknown" } else { code })
            );
            svc.flush_one(&key).await.unwrap();
            assert_eq!(fake.sent.lock().unwrap().len(), usize::from(written));
        }
    }
    #[tokio::test]
    async fn transient_preclaim_read_or_refresh_retries_without_external_events() {
        for fail_refresh in [false, true] {
            let fake = Arc::new(Fake {
                sent: Mutex::new(vec![]),
                busy: Mutex::new(false),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                receipts: Mutex::new(std::collections::BTreeMap::new()),
                terminal_after_send: AtomicBool::new(false),
                delivery: SendDelivery::StartNow,
                changed_path_after_send: AtomicBool::new(false),
                revision: std::sync::atomic::AtomicU64::new(1),
                bound: AtomicBool::new(true),
                refresh_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_failures: std::sync::atomic::AtomicUsize::new(0),
                identity: None,
                blocked_session: AtomicBool::new(false),
                read_calls: std::sync::atomic::AtomicUsize::new(0),
                read_failures: std::sync::atomic::AtomicUsize::new(0),
                refresh_failures: std::sync::atomic::AtomicUsize::new(0),
                send_failure: Mutex::new(None),
            });
            let svc = Arc::new(ZcodeQueueService::new(
                SqlLocalQueueStore::new(DeviceStore::memory()),
                fake.clone(),
                Arc::new(Gate),
            ));
            svc.enqueue(EnqueueCommand {
                request_id: "B".into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: "s".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "B".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("B".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
            fake.read_failures
                .store(usize::from(!fail_refresh), Ordering::SeqCst);
            fake.refresh_failures
                .store(usize::from(fail_refresh), Ordering::SeqCst);
            svc.wake.notified().await;
            svc.start();
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if !fake.sent.lock().unwrap().is_empty() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("temporary preclaim error must retry without an event");
            assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
            svc.shutdown();
        }
    }
    #[tokio::test]
    async fn completion_revalidates_success_observed_before_invalidate_is_applied() {
        struct SplitBridge {
            reserved: std::sync::atomic::AtomicU64,
            applied: std::sync::atomic::AtomicU64,
            a_bound: std::sync::atomic::AtomicU64,
            a_activations: std::sync::atomic::AtomicUsize,
            b_attempts: std::sync::atomic::AtomicUsize,
            first_entered: AtomicBool,
            first_release: Notify,
            b_held: AtomicBool,
            b_release: Notify,
            active: std::sync::atomic::AtomicUsize,
            max_active: std::sync::atomic::AtomicUsize,
            sent: Mutex<Vec<String>>,
            lock: Arc<tokio::sync::Mutex<()>>,
        }
        impl QueueHostPort for SplitBridge {
            fn activation_epoch(&self) -> Option<u64> {
                Some(self.reserved.load(Ordering::SeqCst))
            }
            fn session_lock(&self, _: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
                self.lock.clone()
            }
            fn read<'a>(
                &'a self,
                key: &'a TargetKey,
                _: Duration,
            ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
                Box::pin(async move {
                    let applied = self.applied.load(Ordering::SeqCst);
                    if key.session_id == "b" || self.a_bound.load(Ordering::SeqCst) != applied {
                        return Err(ZcodeError::of(codes::NOT_READY));
                    }
                    let mut capabilities = CapabilityView::default();
                    capabilities.send.enabled = true;
                    let active_works = if applied == 1 {
                        vec![ActiveWork {
                            kind: "primaryTurn".into(),
                            foreground_execution_id: Some("old".into()),
                            source_command_id: None,
                        }]
                    } else {
                        vec![]
                    };
                    Ok(BoundQueueSession {
                        target: BoundTarget {
                            session_id: key.session_id.clone(),
                            workspace_path: "/synthetic".into(),
                            workspace_identity: None,
                            workspace_key: "/synthetic".into(),
                            generation: 1,
                            bridge_generation: Some(applied),
                            binding_lease: None,
                        },
                        view: SessionView {
                            session_id: key.session_id.clone(),
                            generation: 1,
                            revision: Some(1),
                            ready: true,
                            pending: vec![],
                            control: Some(ControlView { active_works }),
                            selection: None,
                            capabilities,
                            queue: QueueView {
                                unparsed_items: 0,
                                known: true,
                                paused: Some(false),
                                ..Default::default()
                            },
                            execution_terminal: None,
                            input_routing: None,
                        },
                    })
                })
            }
            fn refresh_target<'a>(
                &'a self,
                key: &'a TargetKey,
                timeout: Duration,
            ) -> BoxFuture<'a, ZResult<BoundTarget>> {
                Box::pin(async move { Ok(self.read(key, timeout).await?.target) })
            }
            fn activate<'a>(
                &'a self,
                key: &'a TargetKey,
                _: Duration,
            ) -> BoxFuture<'a, ZResult<()>> {
                Box::pin(async move {
                    let n = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                    self.max_active.fetch_max(n, Ordering::SeqCst);
                    if key.session_id == "a" {
                        self.a_activations.fetch_add(1, Ordering::SeqCst);
                        self.a_bound
                            .store(self.applied.load(Ordering::SeqCst), Ordering::SeqCst);
                    } else {
                        let attempt = self.b_attempts.fetch_add(1, Ordering::SeqCst);
                        if attempt == 0 {
                            self.first_entered.store(true, Ordering::SeqCst);
                            self.first_release.notified().await;
                            self.active.fetch_sub(1, Ordering::SeqCst);
                            return Err(ZcodeError::of(codes::NOT_READY));
                        }
                        if !self.b_held.swap(true, Ordering::SeqCst) {
                            self.b_release.notified().await;
                        }
                    }
                    self.active.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
            }
            fn send_prepared<'a>(
                &'a self,
                ctx: &'a ActionContext,
                target: &'a BoundTarget,
                body: &'a PreparedSend,
                _: Option<&'a HeldQueueChoice>,
            ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>>
            {
                Box::pin(async move {
                    self.sent.lock().unwrap().push(body.wire_text().into());
                    Ok(ActionReceipt {
                        action_id: ctx.action_id.clone(),
                        session_id: target.session_id.clone(),
                        generation: target.generation,
                        state: ActionState::Accepted,
                        reason_code: None,
                        send_admission: Some(SendAdmission {
                            delivery: SendDelivery::StartNow,
                            input_id: "input".into(),
                        }),
                    })
                })
            }
            fn stop<'a>(
                &'a self,
                _: &'a ActionContext,
                _: &'a BoundTarget,
                _: &'a str,
            ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>>
            {
                Box::pin(async { unreachable!() })
            }
            fn receipt<'a>(
                &'a self,
                _: &'a str,
                _: &'a str,
            ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
                Box::pin(async { Ok(None) })
            }
        }
        let fake = Arc::new(SplitBridge {
            reserved: std::sync::atomic::AtomicU64::new(1),
            applied: std::sync::atomic::AtomicU64::new(1),
            a_bound: std::sync::atomic::AtomicU64::new(0),
            a_activations: std::sync::atomic::AtomicUsize::new(0),
            b_attempts: std::sync::atomic::AtomicUsize::new(0),
            first_entered: AtomicBool::new(false),
            first_release: Notify::new(),
            b_held: AtomicBool::new(false),
            b_release: Notify::new(),
            active: std::sync::atomic::AtomicUsize::new(0),
            max_active: std::sync::atomic::AtomicUsize::new(0),
            sent: Mutex::new(vec![]),
            lock: Arc::new(tokio::sync::Mutex::new(())),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake.clone(),
            Arc::new(Gate),
        ));
        for session in ["a", "b"] {
            svc.enqueue(EnqueueCommand {
                request_id: session.into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: session.into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: session.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(session.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        svc.start();
        let (_tx, rx) = tokio::sync::broadcast::channel(64);
        let listener = tokio::spawn(crate::remote::run_queue_listener(svc.clone(), rx, true));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !fake.first_entered.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(fake.a_activations.load(Ordering::SeqCst), 1);
        fake.reserved.store(2, Ordering::SeqCst);
        fake.first_release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !fake.b_held.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(fake.a_activations.load(Ordering::SeqCst), 2);
        assert_eq!(fake.a_bound.load(Ordering::SeqCst), 1);
        fake.applied.store(2, Ordering::SeqCst);
        fake.a_bound.store(0, Ordering::SeqCst);
        svc.request_connection_ready();
        tokio::time::timeout(Duration::from_secs(2), async {
            while svc.activation_invocations.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(svc.activation_lock.try_lock().is_err());
        fake.b_release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            while fake.a_activations.load(Ordering::SeqCst) < 3
                || fake.a_bound.load(Ordering::SeqCst) != 2
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("completion must revalidate A after invalidate without another paired event");
        assert!(
            fake.sent.lock().unwrap().is_empty(),
            "入队时无可信快照，重新绑定不得自动发送"
        );
        assert_eq!(fake.a_activations.load(Ordering::SeqCst), 3);
        assert_eq!(fake.max_active.load(Ordering::SeqCst), 1);
        svc.shutdown();
        tokio::time::timeout(Duration::from_secs(2), listener)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while fake.active.load(Ordering::SeqCst) != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let a_count = fake.a_activations.load(Ordering::SeqCst);
        let b_count = fake.b_attempts.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fake.a_activations.load(Ordering::SeqCst), a_count);
        assert_eq!(fake.b_attempts.load(Ordering::SeqCst), b_count);
    }
    #[tokio::test]
    async fn paired_during_activation_rebinds_old_success_in_new_bridge_epoch() {
        struct RaceHost {
            epoch: std::sync::atomic::AtomicU64,
            a_bound: std::sync::atomic::AtomicU64,
            a_activations: std::sync::atomic::AtomicUsize,
            b_entered: AtomicBool,
            b_attempts: std::sync::atomic::AtomicUsize,
            release: Notify,
            active: std::sync::atomic::AtomicUsize,
            max_active: std::sync::atomic::AtomicUsize,
            sent: Mutex<Vec<String>>,
            lock: Arc<tokio::sync::Mutex<()>>,
        }
        impl QueueHostPort for RaceHost {
            fn activation_epoch(&self) -> Option<u64> {
                Some(self.epoch.load(Ordering::SeqCst))
            }
            fn session_lock(&self, _: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
                self.lock.clone()
            }
            fn read<'a>(
                &'a self,
                key: &'a TargetKey,
                _: Duration,
            ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
                Box::pin(async move {
                    let epoch = self.epoch.load(Ordering::SeqCst);
                    if key.session_id == "b" || self.a_bound.load(Ordering::SeqCst) != epoch {
                        return Err(ZcodeError::of(codes::NOT_READY));
                    }
                    let mut capabilities = CapabilityView::default();
                    capabilities.send.enabled = true;
                    let active_works = if epoch == 1 {
                        vec![ActiveWork {
                            kind: "primaryTurn".into(),
                            foreground_execution_id: Some("old".into()),
                            source_command_id: None,
                        }]
                    } else {
                        vec![]
                    };
                    Ok(BoundQueueSession {
                        target: BoundTarget {
                            session_id: key.session_id.clone(),
                            workspace_path: "/synthetic".into(),
                            workspace_identity: None,
                            workspace_key: "/synthetic".into(),
                            generation: epoch,
                            bridge_generation: Some(epoch),
                            binding_lease: None,
                        },
                        view: SessionView {
                            session_id: key.session_id.clone(),
                            generation: epoch,
                            revision: Some(1),
                            ready: true,
                            pending: vec![],
                            control: Some(ControlView { active_works }),
                            selection: None,
                            capabilities,
                            queue: QueueView {
                                unparsed_items: 0,
                                known: true,
                                paused: Some(false),
                                ..Default::default()
                            },
                            execution_terminal: None,
                            input_routing: None,
                        },
                    })
                })
            }
            fn refresh_target<'a>(
                &'a self,
                key: &'a TargetKey,
                timeout: Duration,
            ) -> BoxFuture<'a, ZResult<BoundTarget>> {
                Box::pin(async move { Ok(self.read(key, timeout).await?.target) })
            }
            fn activate<'a>(
                &'a self,
                key: &'a TargetKey,
                _: Duration,
            ) -> BoxFuture<'a, ZResult<()>> {
                Box::pin(async move {
                    let n = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                    self.max_active.fetch_max(n, Ordering::SeqCst);
                    if key.session_id == "a" {
                        self.a_activations.fetch_add(1, Ordering::SeqCst);
                        self.a_bound
                            .store(self.epoch.load(Ordering::SeqCst), Ordering::SeqCst);
                    } else {
                        if self.b_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                            self.active.fetch_sub(1, Ordering::SeqCst);
                            return Err(ZcodeError::of(codes::NOT_READY));
                        }
                        if !self.b_entered.swap(true, Ordering::SeqCst) {
                            self.release.notified().await;
                        }
                    }
                    self.active.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                })
            }
            fn send_prepared<'a>(
                &'a self,
                ctx: &'a ActionContext,
                target: &'a BoundTarget,
                body: &'a PreparedSend,
                _: Option<&'a HeldQueueChoice>,
            ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>>
            {
                Box::pin(async move {
                    self.sent.lock().unwrap().push(body.wire_text().into());
                    Ok(ActionReceipt {
                        action_id: ctx.action_id.clone(),
                        session_id: target.session_id.clone(),
                        generation: target.generation,
                        state: ActionState::Accepted,
                        reason_code: None,
                        send_admission: Some(SendAdmission {
                            delivery: SendDelivery::StartNow,
                            input_id: "input".into(),
                        }),
                    })
                })
            }
            fn stop<'a>(
                &'a self,
                _: &'a ActionContext,
                _: &'a BoundTarget,
                _: &'a str,
            ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>>
            {
                Box::pin(async { unreachable!() })
            }
            fn receipt<'a>(
                &'a self,
                _: &'a str,
                _: &'a str,
            ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
                Box::pin(async { Ok(None) })
            }
        }
        let fake = Arc::new(RaceHost {
            epoch: std::sync::atomic::AtomicU64::new(1),
            a_bound: std::sync::atomic::AtomicU64::new(0),
            a_activations: std::sync::atomic::AtomicUsize::new(0),
            b_entered: AtomicBool::new(false),
            b_attempts: std::sync::atomic::AtomicUsize::new(0),
            release: Notify::new(),
            active: std::sync::atomic::AtomicUsize::new(0),
            max_active: std::sync::atomic::AtomicUsize::new(0),
            sent: Mutex::new(vec![]),
            lock: Arc::new(tokio::sync::Mutex::new(())),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake.clone(),
            Arc::new(Gate),
        ));
        for session in ["a", "b"] {
            svc.enqueue(EnqueueCommand {
                request_id: session.into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: session.into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: session.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(session.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        svc.start();
        let (tx, rx) = tokio::sync::broadcast::channel(64);
        let listener = tokio::spawn(crate::remote::run_queue_listener(svc.clone(), rx, true));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !fake.b_entered.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(fake.a_activations.load(Ordering::SeqCst), 1);
        assert!(fake.sent.lock().unwrap().is_empty());
        fake.epoch.store(2, Ordering::SeqCst);
        fake.a_bound.store(0, Ordering::SeqCst);
        tx.send(ControlEvent {
            seq: 1,
            generation: 1,
            session_id: None,
            kind: ControlEventKind::Connection,
            data: serde_json::json!({"state":"paired"}),
            device_id: None,
        })
        .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while svc.activation_invocations.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(
            svc.activation_lock.try_lock().is_err(),
            "old activation still owns the single-flight lock"
        );
        fake.release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            while fake.a_activations.load(Ordering::SeqCst) < 2
                || fake.a_bound.load(Ordering::SeqCst) != 2
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("A must reactivate after reconnect without another event");
        assert!(
            fake.sent.lock().unwrap().is_empty(),
            "无证入队不得因重连自动发送"
        );
        assert_eq!(fake.a_activations.load(Ordering::SeqCst), 2);
        assert_eq!(fake.max_active.load(Ordering::SeqCst), 1);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if svc.activation_lock.try_lock().is_ok() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        fake.b_entered.store(false, Ordering::SeqCst);
        let owner_svc = svc.clone();
        let owner = tokio::spawn(async move { owner_svc.on_connected().await });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !fake.b_entered.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut callers = Vec::new();
        for _ in 0..8 {
            let service = svc.clone();
            callers.push(tokio::spawn(async move { service.on_connected().await }));
        }
        for caller in callers {
            tokio::time::timeout(Duration::from_millis(250), caller)
                .await
                .expect("coalesced callers must not pile up behind the active task")
                .unwrap();
        }
        fake.release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), owner)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fake.max_active.load(Ordering::SeqCst), 1);
        svc.shutdown();
        tokio::time::timeout(Duration::from_secs(2), listener)
            .await
            .unwrap()
            .unwrap();
        let count = fake.a_activations.load(Ordering::SeqCst);
        let b_count = fake.b_attempts.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fake.a_activations.load(Ordering::SeqCst), count);
        assert_eq!(fake.b_attempts.load(Ordering::SeqCst), b_count);
        assert_eq!(fake.active.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn listener_keeps_other_session_terminal_during_activation_retry() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(100),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(true),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake.clone(),
            Arc::new(Gate),
        ));
        for (session, text) in [("a", "A1"), ("a", "A2"), ("a", "A3"), ("blocked", "B1")] {
            svc.enqueue(EnqueueCommand {
                request_id: text.into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: session.into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        svc.start();
        let (tx, rx) = tokio::sync::broadcast::channel(64);
        let listener = tokio::spawn(crate::remote::run_queue_listener(svc.clone(), rx, true));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if fake.activate_calls.load(Ordering::SeqCst) >= 2
                    && fake.sent.lock().unwrap().contains(&"A1".to_string())
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let key = TargetKey {
            session_id: "a".into(),
        };
        let mut view = fake.read(&key, Duration::ZERO).await.unwrap().view;
        view.revision = Some(2);
        view.execution_terminal = Some(ExecutionTerminal {
            input_id: "B-input".into(),
            result_type: "success".into(),
            revision: 2,
        });
        let event = |seq, data| ControlEvent {
            seq,
            generation: 1,
            session_id: Some("a".into()),
            kind: ControlEventKind::Session,
            data,
            device_id: None,
        };
        tx.send(event(1, serde_json::to_value(view).unwrap()))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if svc.observations.lock().unwrap().contains_key("a")
                    || fake.sent.lock().unwrap().contains(&"A2".to_string())
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("terminal event must be consumed while B retries");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if fake.sent.lock().unwrap().contains(&"A2".to_string()) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("A2 must follow first terminal");
        for seq in 2..=72 {
            let view = fake.read(&key, Duration::ZERO).await.unwrap().view;
            tx.send(event(seq, serde_json::to_value(view).unwrap()))
                .unwrap();
            tokio::task::yield_now().await;
        }
        fake.revision.store(101, Ordering::SeqCst);
        let mut final_view = fake.read(&key, Duration::ZERO).await.unwrap().view;
        final_view.execution_terminal = Some(ExecutionTerminal {
            input_id: "A2-input".into(),
            result_type: "success".into(),
            revision: 101,
        });
        tx.send(event(73, serde_json::to_value(final_view).unwrap()))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if fake.sent.lock().unwrap().contains(&"A3".to_string()) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("A must continue after more than 64 frames");
        svc.shutdown();
        tokio::time::timeout(Duration::from_secs(2), listener)
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn recovery_readiness_is_false_until_success() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let svc = ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake,
            Arc::new(Gate),
        );
        assert!(!svc.recovery_ready().await);
        svc.recover().await.unwrap();
        assert!(svc.recovery_ready().await);
    }
    #[tokio::test]
    async fn recovery_is_once_and_never_marks_live_dispatch_unknown() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        svc.recover().await.unwrap();
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        store
            .enqueue(
                &EnqueueCommand {
                    request_id: "B".into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: "B".into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored("B".into()).unwrap(),
                    edited_from: None,
                },
                1,
            )
            .unwrap();
        let target = fake.read(&key, Duration::ZERO).await.unwrap().target;
        store.claim_next(&key, &target, 2).unwrap().unwrap();
        svc.recover().await.unwrap();
        assert_eq!(
            store.view(&actor, &key).unwrap().items[0].state,
            super::super::types::QueueItemState::Dispatching
        );
    }
    #[tokio::test]
    async fn restart_uses_original_dispatch_receipt() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        store
            .enqueue(
                &EnqueueCommand {
                    request_id: "B".into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: "B".into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored("B".into()).unwrap(),
                    edited_from: None,
                },
                1,
            )
            .unwrap();
        let target = fake.read(&key, Duration::ZERO).await.unwrap().target;
        let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
        fake.receipts.lock().unwrap().insert(
            claim.ctx.action_id.clone(),
            ActionReceipt {
                action_id: claim.ctx.action_id.clone(),
                session_id: key.session_id.clone(),
                generation: 1,
                state: ActionState::Accepted,
                reason_code: None,
                send_admission: Some(SendAdmission {
                    delivery: SendDelivery::StartNow,
                    input_id: "B-input".into(),
                }),
            },
        );
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        svc.recover().await.unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert!(view.items.is_empty());
        assert!(!view.auto_drain);
        assert!(!store
            .observe_execution(
                &key,
                &super::super::types::ExecutionObservation {
                    input_id: "B-input".into(),
                    execution_id: None,
                    terminal: true,
                    revision: 100,
                    generation: 1,
                    result_type: Some("success".into()),
                }
            )
            .unwrap());
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn resume_and_prioritize_before_unconfirmed_review_are_rejected_without_side_effects() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        for text in ["A", "B"] {
            svc.enqueue(EnqueueCommand {
                request_id: text.into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        // 重启恢复：A accepted/startNow 无终态，B queued。
        let target = fake.read(&key, Duration::ZERO).await.unwrap().target;
        let claim = store.claim_next(&key, &target, 2).unwrap().unwrap();
        fake.receipts.lock().unwrap().insert(
            claim.ctx.action_id.clone(),
            ActionReceipt {
                action_id: claim.ctx.action_id.clone(),
                session_id: key.session_id.clone(),
                generation: 1,
                state: ActionState::Accepted,
                reason_code: None,
                send_admission: Some(SendAdmission {
                    delivery: SendDelivery::StartNow,
                    input_id: "A-input".into(),
                }),
            },
        );
        svc.recover().await.unwrap();
        let before = store.view(&actor, &key).unwrap();
        assert!(!before.auto_drain);
        assert_eq!(before.pause_reason.as_deref(), Some("unconfirmed"));

        let error = svc
            .resume(&actor, &key, "resume-before-review", before.version)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, codes::QUEUE_REVIEW_REQUIRED);
        let after = store.view(&actor, &key).unwrap();
        assert_eq!(after.version, before.version);
        assert!(!after.auto_drain);

        let b = after
            .items
            .iter()
            .find(|item| item.text_preview == "B")
            .unwrap();
        let error = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "priority-before-review".into(),
                    item_id: b.item_id.clone(),
                    expected_version: b.item_version,
                    confirm_stop: false,
                    expected_execution_id: None,
                    held_queue: None,
                },
            )
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, codes::QUEUE_REVIEW_REQUIRED);
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        // 新 priority 操作已落账但被明确判失败；关键是零 stop / 零 send，绝不静默成功。
        assert_eq!(
            store
                .operation(&actor, "priority-before-review")
                .unwrap()
                .unwrap()
                .state,
            super::super::types::QueueOperationState::Failed
        );

        // 核对只清屏障、不重发；确认并继续只发 B 一次，重复请求幂等。
        svc.acknowledge_unconfirmed(&actor, &key, &claim.ctx.action_id, "review-ack")
            .await
            .unwrap();
        let reviewed = store.view(&actor, &key).unwrap();
        assert!(!reviewed.auto_drain);
        let resumed = svc
            .resume(&actor, &key, "continue", reviewed.version)
            .await
            .unwrap();
        assert!(resumed.auto_drain);
        assert!(
            svc.resume(&actor, &key, "continue", reviewed.version)
                .await
                .unwrap()
                .auto_drain
        );
        svc.flush_one(&key).await.unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
    }

    #[tokio::test]
    async fn older_terminal_cannot_override_newer_running_observation() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store, fake.clone(), Arc::new(Gate));
        let key = TargetKey {
            session_id: "session".into(),
        };
        for text in ["B", "C"] {
            svc.enqueue(EnqueueCommand {
                request_id: text.into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        svc.flush_one(&key).await.unwrap();
        let mut older = fake.read(&key, Duration::ZERO).await.unwrap().view;
        older.revision = Some(2);
        older.execution_terminal = Some(ExecutionTerminal {
            input_id: "B-input".into(),
            result_type: "success".into(),
            revision: 2,
        });
        svc.on_session(&older);
        let mut newer = older.clone();
        newer.revision = Some(3);
        newer.execution_terminal = None;
        newer
            .control
            .as_mut()
            .unwrap()
            .active_works
            .push(ActiveWork {
                source_command_id: Some("B-input".into()),
                kind: "primaryTurn".into(),
                foreground_execution_id: Some("E-new".into()),
            });
        svc.on_session(&newer);
        fake.revision.store(3, Ordering::SeqCst);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["B"],
            "old terminal cannot beat newer running fact"
        );
    }
    #[tokio::test]
    async fn offline_path_match_pins_first_fresh_identity() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: Some("fresh-identity".into()),
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = ZcodeQueueService::new(store, fake.clone(), Arc::new(Gate));
        let key = TargetKey {
            session_id: "session".into(),
        };
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            },
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        let pinned: Option<String> = db.with(|c| {
            c.query_row(
                "SELECT workspace_identity FROM zcode_send_queue WHERE request_id='B'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(pinned.as_deref(), Some("fresh-identity"));
    }
    #[tokio::test]
    async fn queued_item_changed_workspace_pauses_without_dispatch() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: Some("old".into()),
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        let _ = svc.flush_one(&key).await;
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(
            !store.view(&actor, &key).unwrap().auto_drain,
            "changed target must pause"
        );
    }
    #[tokio::test]
    async fn changed_workspace_cannot_confirm_previous_execution() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(true),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(true),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        let key = TargetKey {
            session_id: "session".into(),
        };
        let target = fake.read(&key, Duration::ZERO).await.unwrap().target;
        for text in ["B", "C"] {
            svc.enqueue(EnqueueCommand {
                request_id: text.into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        let changed_event = fake.read(&key, Duration::ZERO).await.unwrap();
        svc.on_session(&changed_event.view);
        svc.flush_one(&key).await.unwrap();
        assert!(
            !store
                .view(
                    &QueueActor {
                        device_id: "d".into(),
                        device_name: "phone".into()
                    },
                    &key
                )
                .unwrap()
                .auto_drain,
            "changed workspace must pause queue"
        );
        assert!(
            store
                .claim_next(&key, &target, chrono::Utc::now().timestamp_millis())
                .unwrap()
                .is_none(),
            "terminal from changed workspace cannot release barrier"
        );
        let changed = fake.read(&key, Duration::ZERO).await.unwrap();
        svc.on_session(&changed.view);
        let _ = svc.flush_one(&key).await;
        fake.changed_path_after_send.store(false, Ordering::SeqCst);
        fake.terminal_after_send.store(false, Ordering::SeqCst);
        fake.revision.store(3, Ordering::SeqCst);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["B"],
            "old observation must not revive after workspace returns"
        );
    }
    struct FailedPriorityStop {
        inner: Arc<Fake>,
        written: bool,
        code: &'static str,
        calls: std::sync::atomic::AtomicUsize,
    }
    impl QueueHostPort for FailedPriorityStop {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            self.inner.read(key, timeout)
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn stop<'a>(
            &'a self,
            _ctx: &'a ActionContext,
            _target: &'a BoundTarget,
            _execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let e = ZcodeError::of(self.code);
                Err(if self.written {
                    super::super::super::command::PreparedDispatchError::MayHaveWritten(e)
                } else {
                    super::super::super::command::PreparedDispatchError::BeforeWrite(e)
                })
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    struct BlockingPriorityStop {
        inner: Arc<Fake>,
        entered: Notify,
        release: Notify,
        calls: std::sync::atomic::AtomicUsize,
    }
    impl QueueHostPort for BlockingPriorityStop {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            self.inner.read(key, timeout)
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.entered.notify_one();
                self.release.notified().await;
                self.inner.stop(ctx, target, execution).await
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    #[tokio::test]
    async fn cancelled_prioritize_does_not_repeat_stop() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(BlockingPriorityStop {
            inner: fake.clone(),
            entered: Notify::new(),
            release: Notify::new(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id,
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let cmd = super::super::types::PriorityCommand {
            request_id: "p".into(),
            item_id: item.item_id,
            expected_version: item.item_version,
            confirm_stop: true,
            expected_execution_id: Some("A".into()),
            held_queue: None,
        };
        let worker = svc.clone();
        let a = actor.clone();
        let c = cmd.clone();
        let task = tokio::spawn(async move { worker.prioritize(&a, c).await });
        host.entered.notified().await;
        task.abort();
        host.release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if !fake.sent.lock().unwrap().is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("后台编排应完成");
        svc.prioritize(&actor, cmd).await.unwrap();
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert_eq!(*fake.sent.lock().unwrap(), vec!["C"]);
    }
    #[tokio::test]
    async fn stop_before_write_releases_queued_item_without_send() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(FailedPriorityStop {
            inner: fake.clone(),
            written: false,
            code: codes::NO_SESSION,
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: item.item_id,
                    expected_version: item.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Failed
        );
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(
            view.items[0].state,
            super::super::types::QueueItemState::Queued
        );
        assert!(fake.sent.lock().unwrap().is_empty());
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn stop_unknown_is_zero_send_even_after_restart() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(FailedPriorityStop {
            inner: fake.clone(),
            written: true,
            code: codes::NO_SESSION,
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: item.item_id.clone(),
                    expected_version: item.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Unknown
        );
        store
            .recover(chrono::Utc::now().timestamp_millis())
            .unwrap();
        let recovery = store.pending_priority_recovery().unwrap();
        assert_eq!(recovery.len(), 1);
        assert_eq!(recovery[0].execution_id, "A");
        assert!(svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "new".into(),
                    item_id: item.item_id.clone(),
                    expected_version: item.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None
                }
            )
            .await
            .is_err());
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(
            view.items[0].state,
            super::super::types::QueueItemState::Queued
        );
        assert!(fake.sent.lock().unwrap().is_empty());
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        let other_key = TargetKey {
            session_id: "other".into(),
        };
        assert!(svc
            .acknowledge_priority_unknown(&actor, &other_key, "p")
            .await
            .is_err());
        assert_eq!(
            svc.pending_priority_recovery(&actor, &key).unwrap().len(),
            1
        );
        svc.acknowledge_priority_unknown(&actor, &key, "p")
            .await
            .unwrap();
        let reviewed = store.view(&actor, &key).unwrap();
        assert!(!reviewed.auto_drain);
        *fake.busy.lock().unwrap() = false;
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
        svc.resume(&actor, &key, "resume-after-review", reviewed.version)
            .await
            .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["C"]);
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    }
    struct NewExecutionStop {
        inner: Arc<Fake>,
        switched: AtomicBool,
        calls: std::sync::atomic::AtomicUsize,
    }
    impl QueueHostPort for NewExecutionStop {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            Box::pin(async move {
                let mut b = self.inner.read(key, timeout).await?;
                if self.switched.load(Ordering::SeqCst) {
                    b.view.control.as_mut().unwrap().active_works[0].foreground_execution_id =
                        Some("new-execution".into());
                }
                Ok(b)
            })
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let result = self.inner.stop(ctx, target, execution).await;
                *self.inner.busy.lock().unwrap() = true;
                self.switched.store(true, Ordering::SeqCst);
                result
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    struct PauseInspectStop {
        inner: Arc<Fake>,
        store: SqlLocalQueueStore,
        actor: QueueActor,
        key: TargetKey,
    }
    impl QueueHostPort for PauseInspectStop {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            self.inner.read(key, timeout)
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                assert!(!self.store.view(&self.actor, &self.key).unwrap().auto_drain);
                self.inner.stop(ctx, target, execution).await
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    #[tokio::test]
    async fn resume_uses_queue_version_and_preserves_fifo() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        for text in ["B", "C"] {
            svc.enqueue(EnqueueCommand {
                request_id: text.into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        svc.stop_current(&actor, &key, "stop-request", "A")
            .await
            .unwrap();
        let paused = store.view(&actor, &key).unwrap();
        assert!(svc
            .resume(&actor, &key, "stale", paused.version - 1)
            .await
            .is_err());
        let resumed = svc
            .resume(&actor, &key, "resume", paused.version)
            .await
            .unwrap();
        assert!(resumed.auto_drain);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        assert_eq!(store.view(&actor, &key).unwrap().items[0].text_preview, "C");
    }
    #[tokio::test]
    async fn manual_stop_pauses_before_fifo_can_flush() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let host = Arc::new(PauseInspectStop {
            inner: fake.clone(),
            store: store.clone(),
            actor: actor.clone(),
            key: key.clone(),
        });
        let svc = Arc::new(ZcodeQueueService::new(store.clone(), host, Arc::new(Gate)));
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        svc.stop_current(&actor, &key, "stop-request", "A")
            .await
            .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert!(fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }
    #[tokio::test]
    async fn manual_unknown_survives_recovery_and_blocks_new_stop_and_flush() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(FailedPriorityStop {
            inner: fake.clone(),
            written: true,
            code: codes::NO_SESSION,
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        let result = svc.stop_current(&actor, &key, "stop-1", "A").await.unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Unknown
        );
        store
            .recover(chrono::Utc::now().timestamp_millis())
            .unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(
            svc.resume(&actor, &key, "resume", view.version)
                .await
                .err()
                .unwrap()
                .code,
            codes::QUEUE_REVIEW_REQUIRED
        );
        *fake.busy.lock().unwrap() = false;
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(svc.stop_current(&actor, &key, "stop-2", "A").await.is_err());
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            store
                .unreviewed_manual_stop(&actor, &key)
                .unwrap()
                .as_deref(),
            Some("stop-1")
        );
        svc.acknowledge_manual_stop_unknown(&actor, &key, "stop-1", "review")
            .await
            .unwrap();
        let reviewed = store.view(&actor, &key).unwrap();
        assert!(!reviewed.auto_drain);
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
        svc.resume(&actor, &key, "resume-after-review", reviewed.version)
            .await
            .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        assert!(store
            .unreviewed_manual_stop(&actor, &key)
            .unwrap()
            .is_none());
    }
    #[tokio::test]
    async fn expired_priority_does_not_begin_any_new_write() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id,
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let cmd = super::super::types::PriorityCommand {
            request_id: "p".into(),
            item_id: item.item_id,
            expected_version: item.item_version,
            confirm_stop: true,
            expected_execution_id: Some("A".into()),
            held_queue: None,
        };
        assert!(svc
            .prioritize_inner(
                &actor,
                cmd,
                tokio::time::Instant::now() - Duration::from_millis(1)
            )
            .await
            .is_err());
        assert!(store.operation(&actor, "p").unwrap().is_none());
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
    }
    #[tokio::test]
    async fn deadline_after_stop_claim_emits_zero_stop() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        *svc.before_priority_port.lock().unwrap() = Some(Arc::new(|stage| {
            if stage == "stop" {
                std::thread::sleep(Duration::from_millis(650));
            }
        }));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let cmd = super::super::types::PriorityCommand {
            request_id: "p".into(),
            item_id: item.item_id,
            expected_version: item.item_version,
            confirm_stop: true,
            expected_execution_id: Some("A".into()),
            held_queue: None,
        };
        let result = svc
            .prioritize_inner(
                &actor,
                cmd,
                tokio::time::Instant::now() + Duration::from_millis(500),
            )
            .await
            .unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Failed
        );
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(
            view.items[0].state,
            super::super::types::QueueItemState::Queued
        );
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
    }
    #[tokio::test]
    async fn deadline_after_send_claim_emits_zero_message() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        *svc.before_priority_port.lock().unwrap() = Some(Arc::new(|stage| {
            if stage == "send" {
                std::thread::sleep(Duration::from_millis(650));
            }
        }));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let cmd = super::super::types::PriorityCommand {
            request_id: "p".into(),
            item_id: item.item_id,
            expected_version: item.item_version,
            // F02：空闲直发只允许 confirm_stop=false 且 expected=None 的请求；
            // 本用例验证的是「发送认领后截止」而非停止确认。
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        let result = svc
            .prioritize_inner(
                &actor,
                cmd,
                tokio::time::Instant::now() + Duration::from_millis(500),
            )
            .await
            .unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Failed
        );
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(
            view.items[0].state,
            super::super::types::QueueItemState::Queued
        );
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
    }
    #[tokio::test]
    async fn priority_waits_for_matching_terminal_and_leaves_queue_paused() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let mut items = Vec::new();
        for text in ["B", "C"] {
            items.push(
                svc.enqueue(EnqueueCommand {
                    request_id: text.into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: text.into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored(text.into()).unwrap(),
                    edited_from: None,
                })
                .await
                .unwrap(),
            );
        }
        svc.flush_one(&key).await.unwrap();
        fake.revision.store(2, Ordering::SeqCst);
        let mut wrong = fake.read(&key, Duration::ZERO).await.unwrap().view;
        wrong.execution_terminal = Some(ExecutionTerminal {
            input_id: "other-input".into(),
            result_type: "success".into(),
            revision: 2,
        });
        svc.on_session(&wrong);
        let cmd = |id: &str| super::super::types::PriorityCommand {
            request_id: id.into(),
            item_id: items[1].item_id.clone(),
            expected_version: items[1].item_version,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        let result = svc.prioritize(&actor, cmd("wrong-terminal")).await;
        assert!(
            result.is_err()
                || result.unwrap().state == super::super::types::QueueOperationState::Failed
        );
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        fake.terminal_after_send.store(true, Ordering::SeqCst);
        svc.prioritize(&actor, cmd("correct-terminal"))
            .await
            .unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B", "C"]);
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }
    #[tokio::test]
    async fn dispatched_unknown_requires_review_then_resume_without_resend() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(Some((true, codes::NOT_READY))),
        });
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let mut items = Vec::new();
        for text in ["B", "C"] {
            items.push(
                svc.enqueue(EnqueueCommand {
                    request_id: text.into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: text.into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored(text.into()).unwrap(),
                    edited_from: None,
                })
                .await
                .unwrap(),
            );
        }
        svc.flush_one(&key).await.unwrap();
        let action: String = db.with(|c| {
            c.query_row(
                "SELECT dispatch_action_id FROM zcode_send_queue WHERE request_id='B'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        let paused = store.view(&actor, &key).unwrap();
        assert_eq!(
            svc.resume(&actor, &key, "early", paused.version)
                .await
                .err()
                .unwrap()
                .code,
            codes::QUEUE_REVIEW_REQUIRED
        );
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        assert!(svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: items[1].item_id.clone(),
                    expected_version: items[1].item_version,
                    confirm_stop: false,
                    expected_execution_id: None,
                    held_queue: None
                }
            )
            .await
            .is_err());
        let foreign = QueueActor {
            device_id: "other".into(),
            device_name: "other".into(),
        };
        assert!(svc
            .acknowledge_dispatched_unknown(&foreign, &key, &action, "review-foreign")
            .await
            .is_err());
        assert_eq!(
            store
                .unreviewed_dispatch_unknown(&actor, &key)
                .unwrap()
                .as_deref(),
            Some(action.as_str())
        );
        db.with(|c| c.execute_batch("CREATE TRIGGER fail_unknown_review BEFORE INSERT ON write_audit WHEN NEW.action='zcode_queue_unknown_review' BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap());
        assert!(svc
            .acknowledge_dispatched_unknown(&actor, &key, &action, "review")
            .await
            .is_err());
        assert_eq!(
            store
                .unreviewed_dispatch_unknown(&actor, &key)
                .unwrap()
                .as_deref(),
            Some(action.as_str())
        );
        db.with(|c| c.execute_batch("DROP TRIGGER fail_unknown_review").unwrap());
        svc.acknowledge_dispatched_unknown(&actor, &key, &action, "review")
            .await
            .unwrap();
        let paused = store.view(&actor, &key).unwrap();
        assert!(!paused.auto_drain);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        svc.resume(&actor, &key, "resume", paused.version)
            .await
            .unwrap();
        svc.acknowledge_dispatched_unknown(&actor, &key, &action, "review")
            .await
            .unwrap();
        assert!(store.view(&actor, &key).unwrap().auto_drain);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B", "C"]);
        let state: String = db.with(|c| {
            c.query_row(
                "SELECT state FROM zcode_send_queue WHERE request_id='B'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(state, "unknown");
    }
    #[tokio::test]
    async fn priority_unknown_review_unblocks_next_after_resume() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(Some((true, codes::NOT_READY))),
        });
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let mut items = Vec::new();
        for text in ["B", "C"] {
            items.push(
                svc.enqueue(EnqueueCommand {
                    request_id: text.into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: text.into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored(text.into()).unwrap(),
                    edited_from: None,
                })
                .await
                .unwrap(),
            );
        }
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "priority".into(),
                    item_id: items[0].item_id.clone(),
                    expected_version: items[0].item_version,
                    confirm_stop: false,
                    expected_execution_id: None,
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Unknown
        );
        let action: String = db.with(|c| {
            c.query_row(
                "SELECT dispatch_action_id FROM zcode_send_queue WHERE request_id='B'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        svc.acknowledge_dispatched_unknown(&actor, &key, &action, "review")
            .await
            .unwrap();
        let paused = store.view(&actor, &key).unwrap();
        assert!(!paused.auto_drain);
        svc.resume(&actor, &key, "resume", paused.version)
            .await
            .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B", "C"]);
        assert_eq!(
            store.operation(&actor, "priority").unwrap().unwrap().state,
            super::super::types::QueueOperationState::Unknown
        );
    }
    #[tokio::test]
    async fn priority_and_auto_flush_have_one_winner() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let mut items = Vec::new();
        for text in ["B", "C"] {
            items.push(
                svc.enqueue(EnqueueCommand {
                    request_id: text.into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: text.into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored(text.into()).unwrap(),
                    edited_from: None,
                })
                .await
                .unwrap(),
            );
        }
        let lock = fake.lock.clone();
        let guard = lock.lock().await;
        let flush_svc = svc.clone();
        let flush_key = key.clone();
        let flush = tokio::spawn(async move { flush_svc.flush_one(&flush_key).await });
        let priority_svc = svc.clone();
        let priority_actor = actor.clone();
        let c_id = items[1].item_id.clone();
        let c_version = items[1].item_version;
        let priority = tokio::spawn(async move {
            priority_svc
                .prioritize(
                    &priority_actor,
                    super::super::types::PriorityCommand {
                        request_id: "priority".into(),
                        item_id: c_id,
                        expected_version: c_version,
                        confirm_stop: false,
                        expected_execution_id: None,
                        held_queue: None,
                    },
                )
                .await
        });
        tokio::task::yield_now().await;
        drop(guard);
        let _ = flush.await.unwrap();
        let _ = priority.await.unwrap();
        assert_eq!(fake.sent.lock().unwrap().len(), 1);
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
    }
    #[tokio::test]
    async fn fifo_accepted_without_terminal_blocks_priority() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let mut items = Vec::new();
        for text in ["B", "C"] {
            items.push(
                svc.enqueue(EnqueueCommand {
                    request_id: text.into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: text.into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored(text.into()).unwrap(),
                    edited_from: None,
                })
                .await
                .unwrap(),
            );
        }
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: items[1].item_id.clone(),
                    expected_version: items[1].item_version,
                    confirm_stop: false,
                    expected_execution_id: None,
                    held_queue: None,
                },
            )
            .await;
        assert!(
            result.is_err()
                || result.unwrap().state == super::super::types::QueueOperationState::Failed
        );
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.items[0].item_id, items[1].item_id);
    }
    #[tokio::test]
    async fn new_execution_after_stop_is_not_stopped_again() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(NewExecutionStop {
            inner: fake.clone(),
            switched: AtomicBool::new(false),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: item.item_id,
                    expected_version: item.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Unknown
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }
    struct PriorityTraceHost {
        inner: Arc<Fake>,
        db: DeviceStore,
        events: Mutex<Vec<String>>,
    }
    impl QueueHostPort for PriorityTraceHost {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            self.inner.read(key, timeout)
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("send:{}", body.wire_text()));
                self.inner.send_prepared(ctx, target, body, held).await
            })
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.db.with(|c| { let paused: i64=c.query_row("SELECT auto_drain FROM zcode_queue_state WHERE session_id=?1",[&target.session_id],|r|r.get(0)).unwrap(); assert_eq!(paused,0); let (claimed,action):(i64,String)=c.query_row("SELECT stop_claimed,stop_action_id FROM zcode_queue_operations WHERE request_id='priority'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap(); assert_eq!(claimed,1); assert_eq!(action,ctx.action_id); let mut stmt=c.prepare("SELECT action FROM write_audit WHERE session_id=?1 AND action IN ('zcode_queue_priority','zcode_queue_stop') ORDER BY id").unwrap(); let actions=stmt.query_map([&target.session_id],|r|r.get::<_,String>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap(); assert_eq!(actions,vec!["zcode_queue_priority","zcode_queue_stop"]); });
                {
                    let mut events = self.events.lock().unwrap();
                    events.push("pause_persisted".into());
                    events.push("stop_claimed".into());
                    events.push(format!("stop:{execution}"));
                }
                let receipt = self.inner.stop(ctx, target, execution).await?;
                assert_eq!(receipt.state, ActionState::Confirmed);
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("terminal:{execution}"));
                Ok(receipt)
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    #[tokio::test]
    async fn priority_persists_pause_and_claim_before_one_stop_and_one_send() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let host = Arc::new(PriorityTraceHost {
            inner: fake.clone(),
            db,
            events: Mutex::new(vec![]),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let mut items = Vec::new();
        for text in ["B", "C"] {
            items.push(
                svc.enqueue(EnqueueCommand {
                    request_id: text.into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: text.into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored(text.into()).unwrap(),
                    edited_from: None,
                })
                .await
                .unwrap(),
            );
        }
        svc.prioritize(
            &actor,
            super::super::types::PriorityCommand {
                request_id: "priority".into(),
                item_id: items[1].item_id.clone(),
                expected_version: items[1].item_version,
                confirm_stop: true,
                expected_execution_id: Some("A".into()),
                held_queue: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            *host.events.lock().unwrap(),
            vec![
                "pause_persisted",
                "stop_claimed",
                "stop:A",
                "terminal:A",
                "send:C"
            ]
        );
        assert_eq!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.starts_with("stop:"))
                .count(),
            1
        );
        assert_eq!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.starts_with("send:"))
                .count(),
            1
        );
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.items[0].item_id, items[0].item_id);
    }

    // ==== F02：确认绑定的回合在服务端新鲜视图中已失效时，不得改为空闲直发 ====
    // 缺陷：`prioritize_inner` 只在 `activeWorks` 非空时核对 `expected_execution_id`；
    // 客户端带 A 的确认、服务端首读已空闲时，旧实现会跳过 stop 直接发送所选项。
    // 下面用可控回合形状 host 记录 stop/send 调用，锁死「确认停止失效 = 0/0 且队列项
    // 保留」，同时保留正常路径「A 在场 → stop 1 + send 1」。

    /// 可控回合形状 host：`works` 代表**当次新鲜视图**里的 activeWorks；stop/send
    /// 只记录调用（含 stop 的执行 ID），不写真实端口——被拒绝时断言 0 次。
    struct TurnShapeHost {
        inner: Arc<Fake>,
        works: Mutex<Vec<ActiveWork>>,
        /// F06：当次新鲜视图里的官方队列形状（inputRouting 与 items）。
        queue: Mutex<(Option<InputRoutingView>, Vec<QueueItemView>)>,
        queue_known: AtomicBool,
        /// F06：stop 端口返回前替换官方队列（模拟停止后队列变化）。
        after_stop_queue: Mutex<Option<(Option<InputRoutingView>, Vec<QueueItemView>)>>,
        after_stop_known: Mutex<Option<bool>>,
        stop_executions: Mutex<Vec<String>>,
        send_calls: std::sync::atomic::AtomicUsize,
        sent_held: Mutex<Vec<Option<HeldQueueChoice>>>,
        /// F06 轮 2：服务层交给插队 send 端口的队列期待值（断言 plumbing）。
        send_expectations: Mutex<Vec<PriorityQueueExpectation>>,
        /// F06 轮 2：模拟命令层在最终写前发现队列漂移并 BeforeWrite 拒绝。
        send_before_write_mismatch: std::sync::atomic::AtomicBool,
        /// **C01**：模拟命令层写前拒绝时携带的冻结码（`Some` 优先于
        /// `send_before_write_mismatch`；用于覆盖 not_ready 等非 invalid_action 的
        /// 写前拒绝）。
        send_before_write_error: Mutex<Option<&'static str>>,
        /// **C01**：把当次视图标记为「有 N 条官方条目未解析」（丢条投影）。
        /// `0` = 完整投影；`> 0` 时插队路径必须在任何 stop/send 之前拒绝。
        unparsed: std::sync::atomic::AtomicUsize,
    }

    impl QueueHostPort for TurnShapeHost {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            Box::pin(async move {
                let mut bound = self.inner.read(key, timeout).await?;
                bound.view.control = Some(ControlView {
                    active_works: self.works.lock().unwrap().clone(),
                });
                let (routing, items) = self.queue.lock().unwrap().clone();
                bound.view.input_routing = routing;
                bound.view.queue.items = items;
                bound.view.queue.known = self.queue_known.load(Ordering::SeqCst);
                bound.view.queue.unparsed_items = self.unparsed.load(Ordering::SeqCst);
                Ok(bound)
            })
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            _body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.send_calls.fetch_add(1, Ordering::SeqCst);
                self.sent_held.lock().unwrap().push(held.cloned());
                Ok(ActionReceipt {
                    action_id: ctx.action_id.clone(),
                    session_id: target.session_id.clone(),
                    generation: target.generation,
                    state: ActionState::Accepted,
                    reason_code: None,
                    send_admission: Some(SendAdmission {
                        delivery: SendDelivery::StartNow,
                        input_id: "B-input".into(),
                    }),
                })
            })
        }
        fn send_prepared_priority<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
            expected_queue: &'a PriorityQueueExpectation,
            _send_state: (bool, tokio::time::Instant),
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.send_expectations
                    .lock()
                    .unwrap()
                    .push(expected_queue.clone());
                if let Some(code) = *self.send_before_write_error.lock().unwrap() {
                    return Err(
                        super::super::super::command::PreparedDispatchError::BeforeWrite(
                            ZcodeError::of(code),
                        ),
                    );
                }
                if self.send_before_write_mismatch.load(Ordering::SeqCst) {
                    return Err(
                        super::super::super::command::PreparedDispatchError::BeforeWrite(
                            ZcodeError::of(codes::INVALID_ACTION),
                        ),
                    );
                }
                self.send_prepared(ctx, target, body, held).await
            })
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.stop_executions
                    .lock()
                    .unwrap()
                    .push(execution.to_owned());
                // 停止后宿主进入空闲：后续新鲜读取用于校验「可发送」。
                *self.works.lock().unwrap() = vec![];
                if let Some((routing, items)) = self.after_stop_queue.lock().unwrap().take() {
                    *self.queue.lock().unwrap() = (routing, items);
                }
                if let Some(known) = self.after_stop_known.lock().unwrap().take() {
                    self.queue_known.store(known, Ordering::SeqCst);
                }
                Ok(ActionReceipt {
                    action_id: ctx.action_id.clone(),
                    session_id: target.session_id.clone(),
                    generation: target.generation,
                    state: ActionState::Confirmed,
                    reason_code: None,
                    send_admission: None,
                })
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }

    fn turn_shape_setup(
        works: Vec<ActiveWork>,
    ) -> (
        Arc<ZcodeQueueService>,
        Arc<TurnShapeHost>,
        SqlLocalQueueStore,
    ) {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let host = Arc::new(TurnShapeHost {
            inner: fake,
            works: Mutex::new(works),
            queue: Mutex::new((None, vec![])),
            queue_known: AtomicBool::new(true),
            after_stop_queue: Mutex::new(None),
            after_stop_known: Mutex::new(None),
            stop_executions: Mutex::new(vec![]),
            send_calls: std::sync::atomic::AtomicUsize::new(0),
            sent_held: Mutex::new(vec![]),
            send_expectations: Mutex::new(vec![]),
            send_before_write_mismatch: std::sync::atomic::AtomicBool::new(false),
            send_before_write_error: Mutex::new(None),
            unparsed: std::sync::atomic::AtomicUsize::new(0),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        (svc, host, store)
    }

    async fn enqueue_priority_item(
        svc: &Arc<ZcodeQueueService>,
        actor: &QueueActor,
        request_id: &str,
        text: &str,
    ) -> EnqueueReceipt {
        svc.enqueue(EnqueueCommand {
            request_id: request_id.into(),
            actor: actor.clone(),
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: text.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(text.into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap()
    }

    fn confirm_stop_cmd(
        receipt: &EnqueueReceipt,
        expected: Option<&str>,
    ) -> super::super::types::PriorityCommand {
        super::super::types::PriorityCommand {
            request_id: "priority".into(),
            item_id: receipt.item_id.clone(),
            expected_version: receipt.item_version,
            confirm_stop: true,
            expected_execution_id: expected.map(str::to_owned),
            held_queue: None,
        }
    }

    fn assert_zero_ports_and_item_queued(
        host: &TurnShapeHost,
        store: &SqlLocalQueueStore,
        actor: &QueueActor,
        item_id: &str,
    ) {
        assert!(
            host.stop_executions.lock().unwrap().is_empty(),
            "不得调用 stop 端口: {:?}",
            host.stop_executions.lock().unwrap()
        );
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "不得调用 send 端口"
        );
        let view = store
            .view(
                actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert!(
            view.items
                .iter()
                .any(|item| item.item_id == item_id && item.state == QueueItemState::Queued),
            "队列项必须保持待发: {:?}",
            view.items
                .iter()
                .map(|item| (&item.item_id, &item.state))
                .collect::<Vec<_>>()
        );
    }

    async fn prioritize_err(
        svc: &Arc<ZcodeQueueService>,
        actor: &QueueActor,
        cmd: super::super::types::PriorityCommand,
    ) -> crate::services::zcode_control::ZcodeError {
        match svc.prioritize(actor, cmd).await {
            Ok(_) => panic!("目标已变化的确认停止必须被拒绝（零 stop/send）"),
            Err(error) => error,
        }
    }

    #[tokio::test]
    async fn f02_confirmed_stop_never_sends_when_fresh_view_is_idle() {
        // 客户端仍看到 A 并带 A 的确认，但服务端首读已空闲（A 刚结束）。
        let (svc, host, store) = turn_shape_setup(vec![]);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let error = prioritize_err(&svc, &actor, confirm_stop_cmd(&item, Some("A"))).await;
        assert_eq!(error.code, codes::STOP_TARGET_CHANGED);
        assert_zero_ports_and_item_queued(&host, &store, &actor, &item.item_id);
    }

    #[tokio::test]
    async fn f02_confirmed_stop_never_sends_when_target_turn_is_now_b() {
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("B".into()),
        }]);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let error = prioritize_err(&svc, &actor, confirm_stop_cmd(&item, Some("A"))).await;
        assert_eq!(error.code, codes::STOP_TARGET_CHANGED);
        assert_zero_ports_and_item_queued(&host, &store, &actor, &item.item_id);
    }

    #[tokio::test]
    async fn f02_confirmed_stop_never_sends_when_multiple_primary_turns_remain() {
        let (svc, host, store) = turn_shape_setup(vec![
            ActiveWork {
                source_command_id: None,
                kind: "primaryTurn".into(),
                foreground_execution_id: Some("A".into()),
            },
            ActiveWork {
                source_command_id: None,
                kind: "primaryTurn".into(),
                foreground_execution_id: Some("B".into()),
            },
        ]);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let error = prioritize_err(&svc, &actor, confirm_stop_cmd(&item, Some("A"))).await;
        assert_eq!(error.code, codes::TARGET_AMBIGUOUS);
        assert_zero_ports_and_item_queued(&host, &store, &actor, &item.item_id);
    }

    #[tokio::test]
    async fn f02_confirmed_stop_never_sends_when_bound_turn_has_other_work() {
        // A 仍在，但同时出现非 primaryTurn 工作：无法唯一确定要终止的回合。
        let (svc, host, store) = turn_shape_setup(vec![
            ActiveWork {
                source_command_id: None,
                kind: "primaryTurn".into(),
                foreground_execution_id: Some("A".into()),
            },
            ActiveWork {
                source_command_id: None,
                kind: "subAgent".into(),
                foreground_execution_id: Some("S1".into()),
            },
        ]);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let error = prioritize_err(&svc, &actor, confirm_stop_cmd(&item, Some("A"))).await;
        assert_eq!(error.code, codes::TARGET_AMBIGUOUS);
        assert_zero_ports_and_item_queued(&host, &store, &actor, &item.item_id);
    }

    #[tokio::test]
    async fn f02_confirmed_stop_still_stops_once_and_sends_once_when_turn_is_bound() {
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let operation = svc
            .prioritize(&actor, confirm_stop_cmd(&item, Some("A")))
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Completed
        );
        assert_eq!(*host.stop_executions.lock().unwrap(), vec!["A".to_owned()]);
        assert_eq!(host.send_calls.load(Ordering::SeqCst), 1);
        let view = store
            .view(
                &actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert!(
            view.items.is_empty(),
            "正常路径的所选项已发送，不再留在待发视图: {:?}",
            view.items
                .iter()
                .map(|item| (&item.item_id, &item.state))
                .collect::<Vec<_>>()
        );
    }

    /// F06：官方队列项（测试只关心身份/顺序与可写状态）。
    fn official_queue_items(ids: &[&str]) -> Vec<QueueItemView> {
        ids.iter()
            .enumerate()
            .map(|(index, id)| QueueItemView {
                input_id: (*id).to_owned(),
                text: format!("queued {id}"),
                position: Some(index as u32),
                kind: Some("sendText".into()),
                dispatch_state: Some("queued".into()),
                has_attachments: false,
            })
            .collect()
    }

    fn choice_routing() -> Option<InputRoutingView> {
        Some(InputRoutingView {
            mode: "choice".into(),
            reason_code: None,
        })
    }

    fn start_now_routing() -> Option<crate::services::zcode_control::types::InputRoutingView> {
        Some(crate::services::zcode_control::types::InputRoutingView {
            mode: "startNow".into(),
            reason_code: None,
        })
    }

    fn held_queue_choice(disposition: HeldQueueDisposition, ids: &[&str]) -> HeldQueueChoice {
        HeldQueueChoice {
            disposition,
            expected_queue_item_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    fn stop_cmd_with_held(
        receipt: &EnqueueReceipt,
        expected: Option<&str>,
        held: Option<HeldQueueChoice>,
    ) -> super::super::types::PriorityCommand {
        let mut cmd = confirm_stop_cmd(receipt, expected);
        cmd.held_queue = held;
        cmd
    }

    fn queued_item_state(
        store: &SqlLocalQueueStore,
        actor: &QueueActor,
        item_id: &str,
    ) -> Option<QueueItemState> {
        store
            .view(
                actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap()
            .items
            .into_iter()
            .find(|item| item.item_id == item_id)
            .map(|item| item.state)
    }

    #[tokio::test]
    async fn f06_priority_missing_held_queue_never_stops_or_sends() {
        // 官方 choice + 非空队列，但请求没带处置：不得停止/发送，队列项保持待发。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (choice_routing(), official_queue_items(&["q1", "q2"]));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let error = prioritize_err(&svc, &actor, confirm_stop_cmd(&item, Some("A"))).await;
        assert_eq!(error.code, codes::INVALID_ACTION);
        assert_zero_ports_and_item_queued(&host, &store, &actor, &item.item_id);
    }

    #[tokio::test]
    async fn f06_priority_changed_held_queue_ids_never_stop_or_send() {
        // 手机记录的官方队列项已变化（q2 → q3）：CAS 不匹配即拒绝，零 stop/send。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (choice_routing(), official_queue_items(&["q1", "q2"]));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let error = prioritize_err(
            &svc,
            &actor,
            stop_cmd_with_held(
                &item,
                Some("A"),
                Some(held_queue_choice(
                    HeldQueueDisposition::KeepQueueAndSend,
                    &["q1", "q3"],
                )),
            ),
        )
        .await;
        assert_eq!(error.code, codes::INVALID_ACTION);
        assert_zero_ports_and_item_queued(&host, &store, &actor, &item.item_id);
    }

    #[tokio::test]
    async fn f06_priority_reordered_held_queue_ids_never_stop_or_send() {
        // 条目集合相同但顺序变化：顺序也是 CAS 的一部分，必须拒绝。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (choice_routing(), official_queue_items(&["q1", "q2"]));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let error = prioritize_err(
            &svc,
            &actor,
            stop_cmd_with_held(
                &item,
                Some("A"),
                Some(held_queue_choice(
                    HeldQueueDisposition::KeepQueueAndSend,
                    &["q2", "q1"],
                )),
            ),
        )
        .await;
        assert_eq!(error.code, codes::INVALID_ACTION);
        assert_zero_ports_and_item_queued(&host, &store, &actor, &item.item_id);
    }

    #[tokio::test]
    async fn f06_priority_rejects_held_queue_when_official_queue_is_not_choice() {
        // 当前不是 choice+非空却携带处置：不回放陈旧处置，零 stop/send。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (
            Some(InputRoutingView {
                mode: "startNow".into(),
                reason_code: None,
            }),
            official_queue_items(&["q1"]),
        );
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let error = prioritize_err(
            &svc,
            &actor,
            stop_cmd_with_held(
                &item,
                Some("A"),
                Some(held_queue_choice(
                    HeldQueueDisposition::KeepQueueAndSend,
                    &["q1"],
                )),
            ),
        )
        .await;
        assert_eq!(error.code, codes::INVALID_ACTION);
        assert_zero_ports_and_item_queued(&host, &store, &actor, &item.item_id);
    }

    #[tokio::test]
    async fn d23_jump_r04_missing_input_routing_with_non_empty_official_queue_never_stops_or_sends()
    {
        // R04：官方队列非空但 `inputRouting` 缺失 = 处置要求未知（不是「无需处置」）。
        // 无法证明 choice/keep/clear 语义时必须在任何 stop/send 前拒绝；官方队列
        // 不是空队列，不得据此先停当前回合再发所选项。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (None, official_queue_items(&["q1", "q2"]));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let b = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let c = enqueue_priority_item(&svc, &actor, "C", "C").await;
        let d = enqueue_priority_item(&svc, &actor, "D", "D").await;
        let result = svc
            .prioritize(&actor, confirm_stop_cmd(&c, Some("A")))
            .await;
        assert!(
            host.stop_executions.lock().unwrap().is_empty(),
            "路由未知时不得先停止当前回合，实际 stop: {:?}",
            host.stop_executions.lock().unwrap()
        );
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "路由未知时不得发送所选项"
        );
        let error = match result {
            Ok(_) => panic!("缺 inputRouting 且官方队列非空必须在任何 stop/send 前拒绝"),
            Err(error) => error,
        };
        // R04 只约束「不得先停/发送」「剩余项原顺序」。拒绝码沿用既有冻结码即可：
        // 本服务当前按 invalid_action（手机刷新后重新选择）拒绝，未知队列仍是
        // not_ready；两者都是显式拒绝，绝不等于放行。
        assert!(
            error.is(codes::NOT_READY) || error.is(codes::INVALID_ACTION),
            "缺 inputRouting 必须显式拒绝，实际: {error:?}"
        );
        assert_eq!(
            queued_item_state(&store, &actor, &c.item_id),
            Some(QueueItemState::Queued),
            "被拒绝的所选项必须保持待发"
        );
        let view = store
            .view(
                &actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert_eq!(
            queued_previews(&view),
            vec!["B", "C", "D"],
            "拒绝后 B/C/D 必须完整保持原顺序"
        );
        let positions: Vec<u32> = view
            .items
            .iter()
            .filter(|item| item.state == QueueItemState::Queued)
            .map(|item| item.position)
            .collect();
        assert_eq!(positions, vec![1, 2, 3], "队位不得被改序");
        let _ = (b, d);
    }

    #[tokio::test]
    async fn d23_jump_r04_duplicate_official_input_ids_never_stop_or_send() {
        // R04：官方队列返回重复 `inputId` 时身份不完整（同一 ID 不能唯一标定两项）。
        // 路由已给出（auto）且不要求 heldQueue，但重复 ID 仍不得被当成可核对队列；
        // 必须在任何 stop/send 前拒绝，并保持本地 B/C/D 原顺序。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (
            Some(InputRoutingView {
                mode: "startNow".into(),
                reason_code: None,
            }),
            official_queue_items(&["q-same", "q-same"]),
        );
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let b = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let c = enqueue_priority_item(&svc, &actor, "C", "C").await;
        let d = enqueue_priority_item(&svc, &actor, "D", "D").await;
        let result = svc
            .prioritize(&actor, confirm_stop_cmd(&c, Some("A")))
            .await;
        assert!(
            host.stop_executions.lock().unwrap().is_empty(),
            "官方输入 ID 重复时不得先停止当前回合，实际 stop: {:?}",
            host.stop_executions.lock().unwrap()
        );
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "官方输入 ID 重复时不得发送所选项"
        );
        let error = match result {
            Ok(_) => panic!("重复官方输入 ID 必须在任何 stop/send 前拒绝"),
            Err(error) => error,
        };
        // 重复 ID 让队列身份不完整，本服务按 invalid_action 拒绝（未知队列仍为
        // not_ready）；两者都是显式拒绝，绝不等于放行。
        assert!(
            error.is(codes::NOT_READY) || error.is(codes::INVALID_ACTION),
            "重复官方输入 ID 必须显式拒绝，实际: {error:?}"
        );
        assert_eq!(
            queued_item_state(&store, &actor, &c.item_id),
            Some(QueueItemState::Queued),
            "被拒绝的所选项必须保持待发"
        );
        let view = store
            .view(
                &actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert_eq!(
            queued_previews(&view),
            vec!["B", "C", "D"],
            "拒绝后 B/C/D 必须完整保持原顺序"
        );
        let positions: Vec<u32> = view
            .items
            .iter()
            .filter(|item| item.state == QueueItemState::Queued)
            .map(|item| item.position)
            .collect();
        assert_eq!(positions, vec![1, 2, 3], "队位不得被改序");
        let _ = (b, d);
    }

    #[tokio::test]
    async fn d23_jump_unknown_queue_twice_never_stops_or_sends() {
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        host.queue_known.store(false, Ordering::SeqCst);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        enqueue_priority_item(&svc, &actor, "B", "B").await;
        let selected = enqueue_priority_item(&svc, &actor, "C", "C").await;
        enqueue_priority_item(&svc, &actor, "D", "D").await;
        let reads_before_priority = host.inner.read_calls.load(Ordering::SeqCst);
        let result = svc
            .prioritize(&actor, confirm_stop_cmd(&selected, Some("A")))
            .await;
        assert!(
            result.is_err(),
            "连续两次 known=false 不得被当成已知空队列: stop={} send={}",
            host.stop_executions.lock().unwrap().len(),
            host.send_calls.load(Ordering::SeqCst)
        );
        assert_eq!(result.err().unwrap().code, codes::NOT_READY);
        assert_eq!(
            host.inner.read_calls.load(Ordering::SeqCst) - reads_before_priority,
            2
        );
        assert!(host.stop_executions.lock().unwrap().is_empty());
        assert_eq!(host.send_calls.load(Ordering::SeqCst), 0);
        let view = store
            .view(
                &actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert_eq!(
            view.items
                .iter()
                .map(|item| item.text_preview.as_str())
                .collect::<Vec<_>>(),
            vec!["B", "C", "D"]
        );
    }

    #[tokio::test]
    async fn d23_jump_known_to_unknown_after_stop_never_sends() {
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.after_stop_known.lock().unwrap() = Some(false);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        enqueue_priority_item(&svc, &actor, "B", "B").await;
        let selected = enqueue_priority_item(&svc, &actor, "C", "C").await;
        enqueue_priority_item(&svc, &actor, "D", "D").await;
        let operation = svc
            .prioritize(&actor, confirm_stop_cmd(&selected, Some("A")))
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Unknown
        );
        assert_eq!(*host.stop_executions.lock().unwrap(), vec!["A"]);
        assert_eq!(host.send_calls.load(Ordering::SeqCst), 0);
        let view = store
            .view(
                &actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert_eq!(
            view.items
                .iter()
                .map(|item| item.text_preview.as_str())
                .collect::<Vec<_>>(),
            vec!["B", "C", "D"]
        );
    }

    #[tokio::test]
    async fn f06_priority_never_sends_when_queue_changes_after_confirmed_stop() {
        // 停止成功后、发送前的复核发现官方队列条目已换：只 stop 一次，零 send，
        // 操作如实落 unknown（要求人工核对），本地项不得被标成功。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (choice_routing(), official_queue_items(&["q1"]));
        *host.after_stop_queue.lock().unwrap() =
            Some((choice_routing(), official_queue_items(&["q2"])));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let operation = svc
            .prioritize(
                &actor,
                stop_cmd_with_held(
                    &item,
                    Some("A"),
                    Some(held_queue_choice(
                        HeldQueueDisposition::KeepQueueAndSend,
                        &["q1"],
                    )),
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Unknown
        );
        assert_eq!(*host.stop_executions.lock().unwrap(), vec!["A".to_owned()]);
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "停止后队列已变，不得发送"
        );
        assert_eq!(
            queued_item_state(&store, &actor, &item.item_id),
            Some(QueueItemState::Queued),
            "未发送的本地项必须保持待发（人工核对后由用户处置）"
        );
        assert!(host.sent_held.lock().unwrap().is_empty(), "send 端口零调用");
    }

    /// **C01 / R04-A3**：首次新鲜视图的队列投影**丢条**（官方 `items` 里有条目
    /// 解析不出来）时，插队必须在任何 stop/send 之前拒绝。
    ///
    /// 反例（修复前）：`validated_held_queue` 只查 `queue.known`，而
    /// `PriorityQueueExpectation::capture` 会把**残缺**的 ID 列表当作期望身份；
    /// 于是一个「官方队列比手机看到的多一条」的现场会被当成完整队列放行，
    /// 先停当前回合、再发出所选消息。
    #[tokio::test]
    async fn c01_incomplete_official_queue_never_stops_or_sends() {
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        // 展示面看到一条，但官方还有一条解析不出来（丢条投影）。
        //
        // 关键：这里用 `start_now` 路由且**不要求** held_queue —— 旧守卫
        // （`validated_held_queue` 只查 known、`requires_choice` 只看 choice+非空）
        // 在这种形态下会全部通过，唯一会拒绝的就是本轮新增的「投影完整」事实。
        // 用 `choice` 且不带处置会让旧代码也报 INVALID_ACTION，测试就会假绿。
        *host.queue.lock().unwrap() = (start_now_routing(), official_queue_items(&["q1"]));
        host.unparsed.store(1, Ordering::SeqCst);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let b = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let c = enqueue_priority_item(&svc, &actor, "C", "C").await;
        let d = enqueue_priority_item(&svc, &actor, "D", "D").await;

        let result = svc
            .prioritize(&actor, confirm_stop_cmd(&c, Some("A")))
            .await;
        assert!(
            host.stop_executions.lock().unwrap().is_empty(),
            "丢条投影下不得先停止当前回合，实际 stop: {:?}",
            host.stop_executions.lock().unwrap()
        );
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "丢条投影下不得发送所选项"
        );
        let error = match result {
            Ok(_) => panic!("丢条投影必须在任何 stop/send 之前拒绝"),
            Err(error) => error,
        };
        assert!(
            error.is(codes::NOT_READY) || error.is(codes::INVALID_ACTION),
            "丢条投影必须显式拒绝，实际: {error:?}"
        );
        assert_eq!(
            queued_item_state(&store, &actor, &c.item_id),
            Some(QueueItemState::Queued),
            "被拒绝的所选项必须保持待发"
        );
        let view = store
            .view(
                &actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert_eq!(
            queued_previews(&view),
            vec!["B", "C", "D"],
            "拒绝后 B/C/D 必须完整保持原顺序"
        );
        let _ = (b, d);
    }

    /// **C01 正例**：投影完整时插队仍然「最多停一次、只发所选一条」（防过度收紧）。
    #[tokio::test]
    async fn c01_complete_official_queue_priority_stops_once_and_sends_selected() {
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (start_now_routing(), official_queue_items(&[]));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        enqueue_priority_item(&svc, &actor, "B", "B").await;
        let c = enqueue_priority_item(&svc, &actor, "C", "C").await;
        enqueue_priority_item(&svc, &actor, "D", "D").await;

        let operation = svc
            .prioritize(&actor, confirm_stop_cmd(&c, Some("A")))
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Completed
        );
        assert_eq!(
            *host.stop_executions.lock().unwrap(),
            vec!["A".to_owned()],
            "恰好停止一次当前回合"
        );
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            1,
            "只发送所选的那一条"
        );
        let view = store
            .view(
                &actor,
                &TargetKey {
                    session_id: "session".into(),
                },
            )
            .unwrap();
        assert_eq!(
            view.items
                .iter()
                .filter(|item| item.state == QueueItemState::Queued)
                .map(|item| item.text_preview.as_str())
                .collect::<Vec<_>>(),
            vec!["B", "D"],
            "其余项保持原顺序"
        );
    }

    #[tokio::test]
    async fn f06r1_priority_stop_detects_queue_drift_without_held_queue() {
        // review 轮 1 Major 1：非 choice 队列（两次都不要求 held_queue）也必须比较
        // 停止前后的 known + 有序 ID；[q1]→[q2] → send 0、unknown、本地项仍 queued。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (start_now_routing(), official_queue_items(&["q1"]));
        *host.after_stop_queue.lock().unwrap() =
            Some((start_now_routing(), official_queue_items(&["q2"])));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let operation = svc
            .prioritize(&actor, confirm_stop_cmd(&item, Some("A")))
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Unknown
        );
        assert_eq!(*host.stop_executions.lock().unwrap(), vec!["A".to_owned()]);
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "非 choice 队列条目变化同样不得发送"
        );
        assert_eq!(
            queued_item_state(&store, &actor, &item.item_id),
            Some(QueueItemState::Queued),
            "未发送的本地项必须保持待发"
        );
        assert!(host.sent_held.lock().unwrap().is_empty(), "send 端口零调用");
    }

    #[tokio::test]
    async fn f06r2_priority_send_before_write_queue_drift_is_unknown_not_sent() {
        // review 轮 2：服务层复核通过后、命令层最终写前发现队列已变（q1→q2）。
        // 注入的插队 send 端口模拟命令层 BeforeWrite(invalid_action)：send 0 帧、
        // operation unknown、本地项仍 queued；服务层确实把动作前期待值传了下来。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (start_now_routing(), official_queue_items(&["q1"]));
        host.send_before_write_mismatch
            .store(true, Ordering::SeqCst);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let operation = svc
            .prioritize(&actor, confirm_stop_cmd(&item, Some("A")))
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Unknown
        );
        assert_eq!(*host.stop_executions.lock().unwrap(), vec!["A".to_owned()]);
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "命令层写前拒绝必须零 send 帧"
        );
        assert_eq!(
            queued_item_state(&store, &actor, &item.item_id),
            Some(QueueItemState::Queued),
            "未发送的本地项必须保持待发"
        );
        assert_eq!(
            host.send_expectations.lock().unwrap().clone(),
            vec![PriorityQueueExpectation {
                known: true,
                item_ids: vec!["q1".to_owned()],
                held: None,
            }],
            "服务层必须把动作前核验过的官方队列身份交给插队 send 端口"
        );
    }

    #[tokio::test]
    async fn c01_priority_stop_confirmed_before_write_not_ready_is_unknown_queued() {
        // C01：停已确认后，命令层任何写前拒绝（不再只认 invalid_action）都必须按
        // 「回合已停、消息未发」落 unknown：本地项回 queued（版本推进、不冒充失败/完成），
        // priority_request 屏障与暂停保留，供人工核对；且零 send 帧。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (start_now_routing(), official_queue_items(&["q1"]));
        *host.send_before_write_error.lock().unwrap() = Some(codes::NOT_READY);
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let operation = svc
            .prioritize(&actor, confirm_stop_cmd(&item, Some("A")))
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Unknown,
            "停已确认 + 写前 not_ready 必须落 unknown，不得是 failed/completed"
        );
        assert_eq!(*host.stop_executions.lock().unwrap(), vec!["A".to_owned()]);
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "命令层写前拒绝必须零 send 帧"
        );
        let key = TargetKey {
            session_id: "session".into(),
        };
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(
            view.pause_reason.as_deref(),
            Some("unknown"),
            "unknown 必须暂停自动派发"
        );
        let kept = view
            .items
            .iter()
            .find(|entry| entry.item_id == item.item_id)
            .expect("未发送的本地项必须仍在队列里");
        assert_eq!(
            kept.state,
            QueueItemState::Queued,
            "写前拒绝不得把本地项标成失败/完成"
        );
        assert_eq!(
            kept.item_version,
            item.item_version + 2,
            "claim 与回队各推进一次版本，不得回退/重置"
        );
        assert!(
            store.has_review_barrier(&key).unwrap(),
            "priority_request 屏障必须保留（unknown + stop_claimed + queued）"
        );
        let stored = store.operation(&actor, "priority").unwrap().unwrap();
        assert_eq!(
            stored.state,
            super::super::types::QueueOperationState::Unknown
        );
        let failure = stored
            .stop_failure
            .expect("unknown 必须携带停止失败事实供人工核对");
        assert_eq!(failure.phase, "before_write");
        assert_eq!(failure.code, codes::NOT_READY);
    }

    #[tokio::test]
    async fn c01_stop_confirmed_attachment_loss_after_claim_is_unknown_queued() {
        // C01：停已确认、claim 之后附件失效（在 send 端口之前发现）。旧实现按普通
        // SendFailed 收口并清掉 priority_request 屏障；现在必须落 unknown、本地项回
        // queued、屏障保留（回合已经停了，发送意图只能人工核对）。
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().to_string_lossy().into_owned();
        let dir = crate::remote::attachments::attachment_dir(tmp.path(), "session");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c01-attachment.txt");
        std::fs::write(&path, b"synthetic").unwrap();
        let (_svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        let key = TargetKey {
            session_id: "session".into(),
        };
        let host = Arc::new(TempTurnShapeHost {
            inner: host,
            path: workspace.clone(),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        *host.inner.queue.lock().unwrap() = (start_now_routing(), official_queue_items(&["q1"]));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "c01-attachment-item".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: workspace,
                workspace_identity: None,
                draft: QueueDraft {
                    text: "B".into(),
                    attachments: vec![super::super::types::QueuedAttachment {
                        name: "c01-attachment.txt".into(),
                        path: path.to_string_lossy().into_owned(),
                        is_image: false,
                    }],
                },
                prepared: PreparedSend::from_stored("B".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        // claim 之后、发送端口之前删掉附件：stop 已确认，send 从未尝试。
        *svc.before_priority_port.lock().unwrap() = Some(Arc::new(move |stage| {
            if stage == "send" {
                std::fs::remove_file(&path).unwrap();
            }
        }));
        let operation = svc
            .prioritize(&actor, confirm_stop_cmd(&item, Some("A")))
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Unknown,
            "停已确认 + claim 后附件失效必须落 unknown，不得按普通 SendFailed 收口"
        );
        assert_eq!(
            *host.inner.stop_executions.lock().unwrap(),
            vec!["A".to_owned()]
        );
        assert_eq!(
            host.inner.send_calls.load(Ordering::SeqCst),
            0,
            "附件已失效：零 send 帧"
        );
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.pause_reason.as_deref(), Some("unknown"));
        let kept = view
            .items
            .iter()
            .find(|entry| entry.item_id == item.item_id)
            .expect("未发送的本地项必须仍在队列里");
        assert_eq!(kept.state, QueueItemState::Queued);
        assert_eq!(kept.item_version, item.item_version + 2);
        assert!(
            store.has_review_barrier(&key).unwrap(),
            "priority_request 屏障必须保留，不得被 SendFailed 清掉"
        );
        let stored = store.operation(&actor, "priority").unwrap().unwrap();
        assert_eq!(
            stored.state,
            super::super::types::QueueOperationState::Unknown
        );
        let failure = stored
            .stop_failure
            .expect("unknown 必须携带停止失败事实供人工核对");
        assert_eq!(failure.phase, "before_write");
        assert_eq!(failure.code, codes::ATTACHMENT_MISSING);
    }

    /// 只改写工作区路径的 `TurnShapeHost` 包装：附件校验按真实临时工作区进行，
    /// 其余控制面/队列/端口行为全部沿用既有 turn-shape 夹具。
    struct TempTurnShapeHost {
        inner: Arc<TurnShapeHost>,
        path: String,
    }

    impl QueueHostPort for TempTurnShapeHost {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            let inner = self.inner.clone();
            let path = self.path.clone();
            Box::pin(async move {
                let mut bound = inner.read(key, timeout).await?;
                bound.target.workspace_path = path.clone();
                bound.target.workspace_key = path;
                Ok(bound)
            })
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            let inner = self.inner.clone();
            let path = self.path.clone();
            Box::pin(async move {
                let mut target = inner.refresh_target(key, timeout).await?;
                target.workspace_path = path.clone();
                target.workspace_key = path;
                Ok(target)
            })
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn send_prepared_priority<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
            expected_queue: &'a PriorityQueueExpectation,
            send_state: (bool, tokio::time::Instant),
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner
                .send_prepared_priority(ctx, target, body, held, expected_queue, send_state)
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.stop(ctx, target, execution)
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }

    #[tokio::test]
    async fn f06r3_priority_send_drift_after_device_rename_is_unknown_and_reviewable() {
        // review 轮 3：条目入队后设备改名（device_id 稳定不变）。命令层写前失配的
        // 收口必须按稳定身份匹配，不能因条目行仍留旧设备名而查不到行、把本地项
        // 永久卡在 dispatching。核对闭环必须可达（unknown + stop_claimed + queued）。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        *host.queue.lock().unwrap() = (start_now_routing(), official_queue_items(&["q1"]));
        host.send_before_write_mismatch
            .store(true, Ordering::SeqCst);
        let original = QueueActor {
            device_id: "d".into(),
            device_name: "phone-old".into(),
        };
        let renamed = QueueActor {
            device_id: "d".into(),
            device_name: "phone-new".into(),
        };
        // 条目按旧名入队；插队请求来自改名后的同一设备（同一 device_id）。
        let item = enqueue_priority_item(&svc, &original, "B", "B").await;
        let operation = svc
            .prioritize(&renamed, confirm_stop_cmd(&item, Some("A")))
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Unknown
        );
        assert_eq!(*host.stop_executions.lock().unwrap(), vec!["A".to_owned()]);
        assert_eq!(
            host.send_calls.load(Ordering::SeqCst),
            0,
            "命令层写前拒绝必须零 send 帧"
        );
        assert_eq!(
            queued_item_state(&store, &renamed, &item.item_id),
            Some(QueueItemState::Queued),
            "改名不得让条目卡在 dispatching"
        );
        let key = TargetKey {
            session_id: "session".into(),
        };
        assert!(
            store.has_review_barrier(&key).unwrap(),
            "unknown 必须形成人工核对 barrier"
        );
        store
            .acknowledge_priority_unknown(
                &renamed,
                "priority",
                chrono::Utc::now().timestamp_millis(),
            )
            .unwrap();
        assert!(
            !store.has_review_barrier(&key).unwrap(),
            "人工核对后 barrier 必须解除"
        );
        assert_eq!(
            queued_item_state(&store, &renamed, &item.item_id),
            Some(QueueItemState::Queued)
        );
    }

    #[tokio::test]
    async fn f06_priority_stops_once_and_sends_with_validated_held_queue() {
        // 正常路径：处置与官方队列逐项一致 → stop 1 + send 1，端口收到正确处置。
        let (svc, host, store) = turn_shape_setup(vec![ActiveWork {
            source_command_id: None,
            kind: "primaryTurn".into(),
            foreground_execution_id: Some("A".into()),
        }]);
        let held = held_queue_choice(HeldQueueDisposition::ClearQueueAndSend, &["q1", "q2"]);
        *host.queue.lock().unwrap() = (choice_routing(), official_queue_items(&["q1", "q2"]));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let item = enqueue_priority_item(&svc, &actor, "B", "B").await;
        let operation = svc
            .prioritize(
                &actor,
                stop_cmd_with_held(&item, Some("A"), Some(held.clone())),
            )
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Completed
        );
        assert_eq!(*host.stop_executions.lock().unwrap(), vec!["A".to_owned()]);
        assert_eq!(host.send_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            host.sent_held.lock().unwrap().clone(),
            vec![Some(held)],
            "发送端口必须收到经新鲜视图 CAS 验证的官方队列处置"
        );
        assert_eq!(queued_item_state(&store, &actor, &item.item_id), None);
    }

    #[tokio::test]
    async fn cancelled_manual_stop_finishes_without_repeating_frame() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(BlockingPriorityStop {
            inner: fake.clone(),
            entered: Notify::new(),
            release: Notify::new(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let task_svc = svc.clone();
        let task_actor = actor.clone();
        let task_key = key.clone();
        let task = tokio::spawn(async move {
            task_svc
                .stop_current(&task_actor, &task_key, "stop", "A")
                .await
        });
        host.entered.notified().await;
        task.abort();
        host.release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if store
                    .operation(&actor, "stop")
                    .unwrap()
                    .is_some_and(|o| o.state == super::super::types::QueueOperationState::Completed)
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let replay = svc.stop_current(&actor, &key, "stop", "A").await.unwrap();
        assert_eq!(
            replay.state,
            super::super::types::QueueOperationState::Completed
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }
    #[tokio::test]
    async fn priority_claim_reopen_never_repeats_stop_or_sends() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            let _ = crate::database::schema::init(&conn);
            crate::database::migration::migrate(&conn).unwrap();
            SqlLocalQueueStore::new(DeviceStore::Owned(Arc::new(std::sync::Mutex::new(conn))))
        };
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item;
        let action;
        {
            let store = open();
            item = store
                .enqueue(
                    &EnqueueCommand {
                        request_id: "C".into(),
                        actor: actor.clone(),
                        session_id: key.session_id.clone(),
                        workspace_path: "/synthetic".into(),
                        workspace_identity: None,
                        draft: QueueDraft {
                            text: "C".into(),
                            attachments: vec![],
                        },
                        prepared: PreparedSend::from_stored("C".into()).unwrap(),
                        edited_from: None,
                    },
                    1,
                )
                .unwrap();
            let owner = store
                .begin_priority(
                    &actor,
                    &super::super::types::PriorityCommand {
                        request_id: "p".into(),
                        item_id: item.item_id.clone(),
                        expected_version: item.item_version,
                        confirm_stop: true,
                        expected_execution_id: Some("A".into()),
                        held_queue: None,
                    },
                    2,
                )
                .unwrap();
            action = owner.stop_action_id;
            assert!(store.mark_stop_claimed(&actor, "p", 1, "A").unwrap());
        }
        let store = open();
        store.recover(3).unwrap();
        let recovery = store.pending_priority_recovery().unwrap();
        assert_eq!(recovery.len(), 1);
        assert_eq!(recovery[0].stop_action_id, action);
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let cmd = super::super::types::PriorityCommand {
            request_id: "p".into(),
            item_id: item.item_id,
            expected_version: item.item_version,
            confirm_stop: true,
            expected_execution_id: Some("A".into()),
            held_queue: None,
        };
        assert_eq!(
            svc.prioritize(&actor, cmd.clone()).await.unwrap().state,
            super::super::types::QueueOperationState::Unknown
        );
        let mut changed = cmd;
        changed.request_id = "new".into();
        assert!(svc.prioritize(&actor, changed).await.is_err());
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }
    struct RecoveryReceiptHost {
        inner: Arc<Fake>,
        reads: Mutex<Vec<(String, String)>>,
    }
    impl QueueHostPort for RecoveryReceiptHost {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            self.inner.read(key, timeout)
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.stop(ctx, target, execution)
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            Box::pin(async move {
                self.reads
                    .lock()
                    .unwrap()
                    .push((action.into(), device.into()));
                self.inner.receipt(action, device).await
            })
        }
    }
    #[tokio::test]
    async fn priority_recovery_reads_original_stop_receipt_without_writes() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = store
            .enqueue(
                &EnqueueCommand {
                    request_id: "C".into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: "C".into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored("C".into()).unwrap(),
                    edited_from: None,
                },
                1,
            )
            .unwrap();
        let owner = store
            .begin_priority(
                &actor,
                &super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: item.item_id,
                    expected_version: item.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
                2,
            )
            .unwrap();
        store.mark_stop_claimed(&actor, "p", 1, "A").unwrap();
        let host = Arc::new(RecoveryReceiptHost {
            inner: fake.clone(),
            reads: Mutex::new(vec![]),
        });
        let svc = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
        svc.recover().await.unwrap();
        assert_eq!(
            *host.reads.lock().unwrap(),
            vec![(owner.stop_action_id, "d".into())]
        );
        assert_eq!(
            store.operation(&actor, "p").unwrap().unwrap().state,
            super::super::types::QueueOperationState::Unknown
        );
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
    }
    #[tokio::test]
    async fn idle_prioritize_does_not_require_preexisting_pause() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        assert!(store.view(&actor, &key).unwrap().auto_drain);
        let cmd = super::super::types::PriorityCommand {
            request_id: "p".into(),
            item_id: item.item_id,
            expected_version: item.item_version,
            confirm_stop: false,
            expected_execution_id: None,
            held_queue: None,
        };
        svc.prioritize(&actor, cmd.clone()).await.unwrap();
        svc.prioritize(&actor, cmd).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["C"]);
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }
    #[tokio::test]
    async fn unconfirmed_or_stale_execution_never_sends_stop_or_message() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        for (request, confirm, expected) in [("unconfirmed", false, "A"), ("stale", true, "old-A")]
        {
            let result = svc
                .prioritize(
                    &actor,
                    super::super::types::PriorityCommand {
                        request_id: request.into(),
                        item_id: item.item_id.clone(),
                        expected_version: item.item_version,
                        confirm_stop: confirm,
                        expected_execution_id: Some(expected.into()),
                        held_queue: None,
                    },
                )
                .await;
            assert!(result.is_err());
        }
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.items[0].item_id, item.item_id);
    }
    #[tokio::test]
    async fn priority_stop_claim_failure_releases_unwritten_item() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        db.with(|c| c.execute_batch("CREATE TRIGGER fail_priority_claim BEFORE INSERT ON write_audit WHEN NEW.action='zcode_queue_stop' BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap());
        assert!(svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: item.item_id.clone(),
                    expected_version: item.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None
                }
            )
            .await
            .is_err());
        assert_eq!(
            store.operation(&actor, "p").unwrap().unwrap().state,
            super::super::types::QueueOperationState::Failed
        );
        let operation = store.operation(&actor, "p").unwrap().unwrap();
        let json = serde_json::to_value(&operation).unwrap();
        assert_eq!(json["stopFailure"]["phase"], "before_write");
        assert_eq!(json["stopFailure"]["code"], codes::STORAGE_FAILED);
        let replay = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: item.item_id.clone(),
                    expected_version: item.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(replay).unwrap(), json);
        assert!(store
            .edit(
                &actor,
                &super::super::types::ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: item.item_version
                },
                3
            )
            .is_ok());
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
    }
    #[tokio::test]
    async fn priority_dispatch_claim_failure_after_stop_is_unknown_not_resend() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        db.with(|c| c.execute_batch("CREATE TRIGGER fail_dispatch_claim BEFORE INSERT ON write_audit WHEN NEW.action='zcode_queue_dispatch' BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap());
        assert!(svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "p".into(),
                    item_id: item.item_id,
                    expected_version: item.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None
                }
            )
            .await
            .is_err());
        assert_eq!(
            store.operation(&actor, "p").unwrap().unwrap().state,
            super::super::types::QueueOperationState::Unknown
        );
        assert!(fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }
    #[tokio::test(start_paused = true)]
    async fn foreground_timeout_keeps_started_stop_alive_and_blocks_next_write() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(BlockingPriorityStop {
            inner: fake.clone(),
            entered: Notify::new(),
            release: Notify::new(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let task_svc = svc.clone();
        let task_actor = actor.clone();
        let task = tokio::spawn(async move {
            task_svc
                .prioritize(
                    &task_actor,
                    super::super::types::PriorityCommand {
                        request_id: "p".into(),
                        item_id: item.item_id,
                        expected_version: item.item_version,
                        confirm_stop: true,
                        expected_execution_id: Some("A".into()),
                        held_queue: None,
                    },
                )
                .await
        });
        host.entered.notified().await;
        tokio::time::advance(Duration::from_secs(60)).await;
        let foreground = task.await.unwrap().unwrap();
        assert_eq!(
            foreground.state,
            super::super::types::QueueOperationState::InFlight
        );
        host.release.notify_one();
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if store
                    .operation(&actor, "p")
                    .unwrap()
                    .is_some_and(|o| o.state == super::super::types::QueueOperationState::Unknown)
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert!(fake.sent.lock().unwrap().is_empty());
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }
    #[tokio::test]
    async fn priority_changed_path_never_stops() {
        priority_mismatched_selected_workspace_never_stops("/old", Some("new-id")).await;
    }
    #[tokio::test]
    async fn priority_changed_identity_never_stops() {
        priority_mismatched_selected_workspace_never_stops("/synthetic", Some("old-id")).await;
    }
    async fn priority_mismatched_selected_workspace_never_stops(
        path: &str,
        identity: Option<&str>,
    ) {
        {
            let fake = Arc::new(Fake {
                sent: Mutex::new(vec![]),
                busy: Mutex::new(true),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                receipts: Mutex::new(std::collections::BTreeMap::new()),
                terminal_after_send: AtomicBool::new(false),
                delivery: SendDelivery::Queue,
                changed_path_after_send: AtomicBool::new(false),
                revision: std::sync::atomic::AtomicU64::new(1),
                bound: AtomicBool::new(true),
                refresh_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_calls: std::sync::atomic::AtomicUsize::new(0),
                activate_failures: std::sync::atomic::AtomicUsize::new(0),
                identity: Some("new-id".into()),
                blocked_session: AtomicBool::new(false),
                read_calls: std::sync::atomic::AtomicUsize::new(0),
                read_failures: std::sync::atomic::AtomicUsize::new(0),
                refresh_failures: std::sync::atomic::AtomicUsize::new(0),
                send_failure: Mutex::new(None),
            });
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let svc = Arc::new(ZcodeQueueService::new(
                store.clone(),
                fake.clone(),
                Arc::new(Gate),
            ));
            let actor = QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            };
            let key = TargetKey {
                session_id: "session".into(),
            };
            let mut selected = None;
            for (text, p, id) in [("B", "/synthetic", Some("new-id")), ("C", path, identity)] {
                let item = svc
                    .enqueue(EnqueueCommand {
                        request_id: text.into(),
                        actor: actor.clone(),
                        session_id: key.session_id.clone(),
                        workspace_path: p.into(),
                        workspace_identity: id.map(str::to_owned),
                        draft: QueueDraft {
                            text: text.into(),
                            attachments: vec![],
                        },
                        prepared: PreparedSend::from_stored(text.into()).unwrap(),
                        edited_from: None,
                    })
                    .await
                    .unwrap();
                if text == "C" {
                    selected = Some(item);
                }
            }
            let item = selected.unwrap();
            let result = svc
                .prioritize(
                    &actor,
                    super::super::types::PriorityCommand {
                        request_id: "p".into(),
                        item_id: item.item_id.clone(),
                        expected_version: item.item_version,
                        confirm_stop: true,
                        expected_execution_id: Some("A".into()),
                        held_queue: None,
                    },
                )
                .await;
            assert!(
                result.is_err()
                    || result.unwrap().state == super::super::types::QueueOperationState::Failed
            );
            let operation = store.operation(&actor, "p").unwrap().unwrap();
            let json = serde_json::to_value(operation).unwrap();
            assert_eq!(json["stopFailure"]["code"], codes::NO_SESSION);
            assert_eq!(json["stopFailure"]["phase"], "before_write");
            assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
            assert!(fake.sent.lock().unwrap().is_empty());
            assert!(store
                .edit(
                    &actor,
                    &super::super::types::ItemCommand {
                        request_id: "edit".into(),
                        item_id: item.item_id,
                        expected_version: item.item_version
                    },
                    3
                )
                .is_ok());
        }
    }
    #[tokio::test]
    async fn manual_claim_failure_safely_closes() {
        manual_claim_failure_case(false).await;
    }
    #[tokio::test]
    async fn manual_claim_and_closure_failure_can_retry() {
        manual_claim_failure_case(true).await;
    }
    async fn manual_claim_failure_case(fail_close: bool) {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        db.with(|c| { c.execute_batch("CREATE TRIGGER fail_manual_claim BEFORE INSERT ON write_audit WHEN NEW.action='zcode_queue_stop_claim' BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap(); if fail_close { c.execute_batch("CREATE TRIGGER fail_manual_close BEFORE INSERT ON write_audit WHEN NEW.action='zcode_queue_stop_end' BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap(); }});
        assert!(svc.stop_current(&actor, &key, "stop", "A").await.is_err());
        if !fail_close {
            assert_eq!(
                store.operation(&actor, "stop").unwrap().unwrap().state,
                super::super::types::QueueOperationState::Failed
            );
        }
        db.with(|c| {
            c.execute_batch(
                "DROP TRIGGER fail_manual_claim; DROP TRIGGER IF EXISTS fail_manual_close;",
            )
            .unwrap();
        });
        let replay = svc.stop_current(&actor, &key, "stop", "A").await.unwrap();
        assert_eq!(
            replay.state,
            super::super::types::QueueOperationState::Failed
        );
        let json = serde_json::to_value(&replay).unwrap();
        assert_eq!(json["stopFailure"]["code"], codes::STORAGE_FAILED);
        assert_eq!(json["stopFailure"]["phase"], "before_write");
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(fake.sent.lock().unwrap().is_empty());
        let paused = store.view(&actor, &key).unwrap();
        assert!(!paused.auto_drain);
        *fake.busy.lock().unwrap() = false;
        svc.resume(&actor, &key, "resume", paused.version)
            .await
            .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
    }
    #[tokio::test]
    async fn manual_reason_needs_evidence() {
        manual_reason_case(codes::NEEDS_EVIDENCE, false).await;
    }
    #[tokio::test]
    async fn manual_reason_stale_generation() {
        manual_reason_case(codes::STALE_GENERATION, false).await;
    }
    #[tokio::test]
    async fn manual_reason_storage_failed() {
        manual_reason_case(codes::STORAGE_FAILED, false).await;
    }
    #[tokio::test]
    async fn manual_reason_may_have_written() {
        manual_reason_case(codes::NO_SESSION, true).await;
    }
    async fn manual_reason_case(code: &'static str, written: bool) {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(FailedPriorityStop {
            inner: fake.clone(),
            written,
            code,
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let operation = svc.stop_current(&actor, &key, "stop", "A").await.unwrap();
        let json = serde_json::to_value(&operation).unwrap();
        assert_eq!(json["stopFailure"]["code"], code);
        assert_eq!(
            json["stopFailure"]["phase"],
            if written {
                "may_have_written"
            } else {
                "before_write"
            }
        );
        assert_eq!(
            serde_json::to_value(svc.stop_current(&actor, &key, "stop", "A").await.unwrap())
                .unwrap(),
            json
        );
        assert_eq!(
            serde_json::to_value(store.operation(&actor, "stop").unwrap().unwrap()).unwrap(),
            json
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn stop_reason_needs_evidence() {
        stop_reason_case(codes::NEEDS_EVIDENCE, false).await;
    }
    #[tokio::test]
    async fn stop_reason_stale_generation() {
        stop_reason_case(codes::STALE_GENERATION, false).await;
    }
    #[tokio::test]
    async fn stop_reason_storage_failed() {
        stop_reason_case(codes::STORAGE_FAILED, false).await;
    }
    #[tokio::test]
    async fn stop_reason_may_have_written() {
        stop_reason_case(codes::NO_SESSION, true).await;
    }
    async fn stop_reason_case(code: &'static str, written: bool) {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(FailedPriorityStop {
            inner: fake.clone(),
            written,
            code,
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let cmd = super::super::types::PriorityCommand {
            request_id: "p".into(),
            item_id: item.item_id,
            expected_version: item.item_version,
            confirm_stop: true,
            expected_execution_id: Some("A".into()),
            held_queue: None,
        };
        let operation = svc.prioritize(&actor, cmd.clone()).await.unwrap();
        let json = serde_json::to_value(&operation).unwrap();
        assert_eq!(json["stopFailure"]["code"], code);
        assert_eq!(
            json["stopFailure"]["phase"],
            if written {
                "may_have_written"
            } else {
                "before_write"
            }
        );
        assert_eq!(
            serde_json::to_value(svc.prioritize(&actor, cmd).await.unwrap()).unwrap(),
            json
        );
        assert_eq!(
            serde_json::to_value(store.operation(&actor, "p").unwrap().unwrap()).unwrap(),
            json
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    struct BreakTargetReadHost {
        inner: Arc<Fake>,
        db: DeviceStore,
        broken: AtomicBool,
    }
    impl QueueHostPort for BreakTargetReadHost {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            self.inner.read(key, timeout)
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            Box::pin(async move {
                let target = self.inner.refresh_target(key, timeout).await?;
                if !self.broken.swap(true, Ordering::SeqCst) {
                    self.db.with(|c| {
                        c.execute_batch(
                            "ALTER TABLE zcode_send_queue RENAME TO synthetic_hidden_queue",
                        )
                        .unwrap()
                    });
                }
                Ok(target)
            })
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.stop(ctx, target, execution)
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    #[tokio::test]
    async fn target_lookup_storage_failure_recovers_without_stop() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let host = Arc::new(BreakTargetReadHost {
            inner: fake.clone(),
            db: db.clone(),
            broken: AtomicBool::new(false),
        });
        let svc = Arc::new(ZcodeQueueService::new(store.clone(), host, Arc::new(Gate)));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let cmd = super::super::types::PriorityCommand {
            request_id: "p".into(),
            item_id: item.item_id.clone(),
            expected_version: item.item_version,
            confirm_stop: true,
            expected_execution_id: Some("A".into()),
            held_queue: None,
        };
        assert!(svc.prioritize(&actor, cmd.clone()).await.is_err());
        db.with(|c| {
            c.execute_batch("ALTER TABLE synthetic_hidden_queue RENAME TO zcode_send_queue")
                .unwrap()
        });
        let replay = svc.prioritize(&actor, cmd.clone()).await.unwrap();
        assert_eq!(
            replay.state,
            super::super::types::QueueOperationState::Failed
        );
        let replay_json = serde_json::to_value(&replay).unwrap();
        assert!(replay_json.get("stopFailure").is_none());
        assert_eq!(
            serde_json::to_value(store.operation(&actor, "p").unwrap().unwrap()).unwrap(),
            replay_json
        );
        assert_eq!(
            serde_json::to_value(svc.prioritize(&actor, cmd).await.unwrap()).unwrap(),
            replay_json
        );
        assert!(store
            .edit(
                &actor,
                &super::super::types::ItemCommand {
                    request_id: "edit".into(),
                    item_id: item.item_id,
                    expected_version: item.item_version
                },
                3
            )
            .is_ok());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn manual_preflight_failure_preserves_reason_for_replay() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(1),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        assert!(svc.stop_current(&actor, &key, "stop", "A").await.is_err());
        let operation = store.operation(&actor, "stop").unwrap().unwrap();
        let json = serde_json::to_value(operation).unwrap();
        assert_eq!(json["stopFailure"]["code"], codes::NOT_READY);
        assert_eq!(json["stopFailure"]["phase"], "before_write");
        assert_eq!(
            serde_json::to_value(svc.stop_current(&actor, &key, "stop", "A").await.unwrap())
                .unwrap(),
            json
        );
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn manual_claim_and_close_fail_then_file_restart_never_forges_reason() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            let _ = crate::database::schema::init(&conn);
            crate::database::migration::migrate(&conn).unwrap();
            DeviceStore::Owned(Arc::new(std::sync::Mutex::new(conn)))
        };
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        {
            let db = open();
            let store = SqlLocalQueueStore::new(db.clone());
            let svc = Arc::new(ZcodeQueueService::new(store, fake.clone(), Arc::new(Gate)));
            db.with(|c|c.execute_batch("CREATE TRIGGER fail_claim BEFORE INSERT ON write_audit WHEN NEW.action='zcode_queue_stop_claim' BEGIN SELECT RAISE(ABORT,'synthetic'); END; CREATE TRIGGER fail_end BEFORE INSERT ON write_audit WHEN NEW.action='zcode_queue_stop_end' BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap());
            assert!(svc.stop_current(&actor, &key, "stop", "A").await.is_err());
            db.with(|c| {
                c.execute_batch("DROP TRIGGER fail_claim; DROP TRIGGER fail_end;")
                    .unwrap()
            });
        }
        let store = SqlLocalQueueStore::new(open());
        store.recover(1).unwrap();
        let operation = store.operation(&actor, "stop").unwrap().unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Failed
        );
        assert!(operation.stop_failure.is_none());
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn pending_manual_failure_cache_is_bounded_and_keyed_by_request() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let svc = ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake,
            Arc::new(Gate),
        );
        for i in 0..200 {
            svc.remember_manual_claim_failure(
                &format!("req-{i}"),
                super::super::types::StopFailure {
                    phase: "before_write".into(),
                    code: format!("code-{i}"),
                },
            );
        }
        let pending = svc.manual_claim_failures.lock().unwrap();
        assert_eq!(pending.len(), 128);
        assert_eq!(pending.get("req-0").unwrap().code, "code-0");
        assert!(!pending.contains_key("req-199"));
    }
    /// 正常回合运行中：本地有一条 accepted/startNow 且无终态的发送（**无重启标记**）。
    /// 此时“插队”必须能先停止当前回合、再发指定项，不能把普通运行中的 accepted
    /// 误判成重启待核对屏障。停止后宿主给出该次发送的终态（真实宿主行为）。
    struct TerminalAfterStop {
        inner: Arc<Fake>,
        stopped: AtomicBool,
    }
    impl QueueHostPort for TerminalAfterStop {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            Box::pin(async move {
                let mut bound = self.inner.read(key, timeout).await?;
                if self.stopped.load(Ordering::SeqCst) {
                    bound.view.revision = Some(2);
                    bound.view.execution_terminal = Some(ExecutionTerminal {
                        input_id: "B-input".into(),
                        result_type: "success".into(),
                        revision: 2,
                    });
                }
                Ok(bound)
            })
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn activate<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<()>> {
            self.inner.activate(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                let receipt = self.inner.stop(ctx, target, execution).await?;
                self.stopped.store(true, Ordering::SeqCst);
                Ok(receipt)
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    #[tokio::test]
    async fn running_accepted_without_restart_flag_still_allows_priority_stop_and_send() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(TerminalAfterStop {
            inner: fake.clone(),
            stopped: AtomicBool::new(false),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(store.clone(), host, Arc::new(Gate)));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let enqueue = |text: &'static str| EnqueueCommand {
            request_id: text.into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: text.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(text.into()).unwrap(),
            edited_from: None,
        };
        svc.enqueue(enqueue("B")).await.unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        // B 已 accepted/startNow 且无终态；宿主此时把该发送视为运行中的回合。
        *fake.busy.lock().unwrap() = true;
        let c = svc.enqueue(enqueue("C")).await.unwrap();

        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "priority".into(),
                    item_id: c.item_id.clone(),
                    expected_version: c.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Completed
        );
        assert!(fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B", "C"]);
        assert!(!store.view(&actor, &key).unwrap().auto_drain);
    }

    #[tokio::test]
    async fn prioritize_c_stops_a_then_sends_only_c() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            fake.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let mut ids = Vec::new();
        for text in ["B", "C"] {
            ids.push(
                svc.enqueue(EnqueueCommand {
                    request_id: text.into(),
                    actor: actor.clone(),
                    session_id: key.session_id.clone(),
                    workspace_path: "/synthetic".into(),
                    workspace_identity: None,
                    draft: QueueDraft {
                        text: text.into(),
                        attachments: vec![],
                    },
                    prepared: PreparedSend::from_stored(text.into()).unwrap(),
                    edited_from: None,
                })
                .await
                .unwrap(),
            );
        }
        svc.prioritize(
            &actor,
            super::super::types::PriorityCommand {
                request_id: "priority".into(),
                item_id: ids[1].item_id.clone(),
                expected_version: ids[1].item_version,
                confirm_stop: true,
                expected_execution_id: Some("A".into()),
                held_queue: None,
            },
        )
        .await
        .unwrap();
        assert!(fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert_eq!(*fake.sent.lock().unwrap(), vec!["C"]);
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.items[0].item_id, ids[0].item_id);
    }
    #[tokio::test]
    async fn unexpected_official_queue_admission_never_resends() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::Queue,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        for text in ["B", "C"] {
            svc.enqueue(EnqueueCommand {
                request_id: text.into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        svc.flush_one(&key).await.unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        let paused = store.view(&actor, &key).unwrap();
        assert!(!paused.auto_drain);
        store
            .resume(&actor, &key, "resume", paused.version)
            .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B", "C"]);
    }
    #[tokio::test]
    async fn terminal_seen_during_ack_wakes_next_fifo_item() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(true),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake.clone(),
            Arc::new(Gate),
        ));
        for text in ["B", "C"] {
            svc.enqueue(EnqueueCommand {
                request_id: text.into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        svc.wake.notified().await;
        svc.start();
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if fake.sent.lock().unwrap().len() == 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("post-ACK terminal must wake C");
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B", "C"]);
        svc.shutdown();
    }
    #[tokio::test]
    async fn worker_start_drains_existing_idle_queue_once() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let svc = Arc::new(ZcodeQueueService::new(
            SqlLocalQueueStore::new(DeviceStore::memory()),
            fake.clone(),
            Arc::new(Gate),
        ));
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            },
            session_id: "session".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        svc.start();
        svc.start();
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if !fake.sent.lock().unwrap().is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("worker must dispatch");
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        svc.shutdown();
    }
    struct BlockingSend {
        inner: Arc<Fake>,
        entered: Notify,
        release: Notify,
    }
    impl QueueHostPort for BlockingSend {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            self.inner.read(key, timeout)
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.entered.notify_one();
                self.release.notified().await;
                self.inner.send_prepared(ctx, target, body, held).await
            })
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.stop(ctx, target, execution)
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    #[tokio::test]
    async fn dispatch_claim_notifies_before_send_ack() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let host = Arc::new(BlockingSend {
            inner: fake,
            entered: Notify::new(),
            release: Notify::new(),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        svc.enqueue(EnqueueCommand {
            request_id: "B".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "B".into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored("B".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        let mut events = svc.subscribe_queue();
        let worker = svc.clone();
        let worker_key = key.clone();
        let task = tokio::spawn(async move { worker.flush_one(&worker_key).await });
        host.entered.notified().await;
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(100), events.recv())
                .await
                .unwrap()
                .unwrap(),
            key.session_id
        );
        assert_eq!(
            serde_json::to_value(store.view(&actor, &key).unwrap()).unwrap()["items"][0]["state"],
            "dispatching"
        );
        host.release.notify_one();
        task.await.unwrap().unwrap();
        let other = TargetKey {
            session_id: "second-session".into(),
        };
        let item = svc
            .enqueue(EnqueueCommand {
                request_id: "C".into(),
                actor: actor.clone(),
                session_id: other.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        let mut priority_events = svc.subscribe_queue();
        let worker = svc.clone();
        let worker_actor = actor.clone();
        let task = tokio::spawn(async move {
            worker
                .prioritize(
                    &worker_actor,
                    super::super::types::PriorityCommand {
                        request_id: "priority-C".into(),
                        item_id: item.item_id,
                        expected_version: item.item_version,
                        confirm_stop: false,
                        expected_execution_id: None,
                        held_queue: None,
                    },
                )
                .await
        });
        host.entered.notified().await;
        assert_eq!(priority_events.recv().await.unwrap(), other.session_id);
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(100), priority_events.recv())
                .await
                .unwrap()
                .unwrap(),
            other.session_id
        );
        assert_eq!(
            serde_json::to_value(store.view(&actor, &other).unwrap()).unwrap()["items"][0]["state"],
            "dispatching"
        );
        host.release.notify_one();
        task.await.unwrap().unwrap();
        // 队列自身事件只能通知订阅端，不能反过来唤醒 worker 形成循环。
        let _ = tokio::time::timeout(Duration::from_millis(10), svc.wake.notified()).await;
        let (tx, rx) = tokio::sync::broadcast::channel(8);
        let listener = tokio::spawn(crate::remote::run_queue_listener(svc.clone(), rx, false));
        tx.send(ControlEvent {
            seq: 1,
            generation: 1,
            session_id: Some(other.session_id.clone()),
            kind: ControlEventKind::LocalQueue,
            data: serde_json::Value::Null,
            device_id: None,
        })
        .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), svc.wake.notified())
                .await
                .is_err()
        );
        svc.shutdown();
        listener.await.unwrap();
    }
    struct TempPathHost {
        inner: Arc<Fake>,
        path: String,
    }
    impl QueueHostPort for TempPathHost {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            Box::pin(async move {
                let mut bound = self.inner.read(key, timeout).await?;
                bound.target.workspace_path = self.path.clone();
                bound.target.workspace_key = self.path.clone();
                Ok(bound)
            })
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            Box::pin(async move { Ok(self.read(key, timeout).await?.target) })
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.send_prepared(ctx, target, body, held)
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.inner.stop(ctx, target, execution)
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }
    #[tokio::test]
    async fn deleted_attachment_never_dispatches() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = crate::remote::attachments::attachment_dir(tmp.path(), "session");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, b"synthetic").unwrap();
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            Arc::new(TempPathHost {
                inner: fake.clone(),
                path: tmp.path().to_string_lossy().into_owned(),
            }),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        svc.enqueue(EnqueueCommand {
            request_id: "attachment".into(),
            actor: actor.clone(),
            session_id: key.session_id.clone(),
            workspace_path: tmp.path().to_string_lossy().into_owned(),
            workspace_identity: None,
            draft: QueueDraft {
                text: "synthetic".into(),
                attachments: vec![super::super::types::QueuedAttachment {
                    name: "sample.txt".into(),
                    path: path.to_string_lossy().into_owned(),
                    is_image: false,
                }],
            },
            prepared: PreparedSend::from_stored("synthetic attachment".into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap();
        std::fs::remove_file(path).unwrap();
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(
            view.items[0].state,
            super::super::types::QueueItemState::Queued
        );
        let second_path = dir.join("second.txt");
        std::fs::write(&second_path, b"synthetic").unwrap();
        let second = svc
            .enqueue(EnqueueCommand {
                request_id: "attachment-C".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: tmp.path().to_string_lossy().into_owned(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "C".into(),
                    attachments: vec![super::super::types::QueuedAttachment {
                        name: "second.txt".into(),
                        path: second_path.to_string_lossy().into_owned(),
                        is_image: false,
                    }],
                },
                prepared: PreparedSend::from_stored("synthetic C".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        std::fs::remove_file(second_path).unwrap();
        *fake.busy.lock().unwrap() = true;
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "priority-C".into(),
                    item_id: second.item_id,
                    expected_version: second.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await;
        assert!(result.is_err());
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(fake.sent.lock().unwrap().is_empty());
        let third_path = dir.join("third.txt");
        std::fs::write(&third_path, b"synthetic").unwrap();
        let third = svc
            .enqueue(EnqueueCommand {
                request_id: "attachment-D".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: tmp.path().to_string_lossy().into_owned(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "D".into(),
                    attachments: vec![super::super::types::QueuedAttachment {
                        name: "third.txt".into(),
                        path: third_path.to_string_lossy().into_owned(),
                        is_image: false,
                    }],
                },
                prepared: PreparedSend::from_stored("synthetic D".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        *fake.busy.lock().unwrap() = false;
        *svc.before_priority_port.lock().unwrap() = Some(Arc::new(move |stage| {
            if stage == "send" {
                std::fs::remove_file(&third_path).unwrap();
            }
        }));
        let operation = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "priority-D".into(),
                    item_id: third.item_id.clone(),
                    expected_version: third.item_version,
                    confirm_stop: false,
                    expected_execution_id: None,
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Failed
        );
        assert!(fake.sent.lock().unwrap().is_empty());
        let view = store.view(&actor, &key).unwrap();
        assert!(view.items.iter().any(|item| item.item_id == third.item_id
            && item.state == super::super::types::QueueItemState::Queued));
        let fourth_path = dir.join("fourth.txt");
        std::fs::write(&fourth_path, b"synthetic").unwrap();
        let fourth = svc
            .enqueue(EnqueueCommand {
                request_id: "attachment-E".into(),
                actor: actor.clone(),
                session_id: key.session_id.clone(),
                workspace_path: tmp.path().to_string_lossy().into_owned(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "E".into(),
                    attachments: vec![super::super::types::QueuedAttachment {
                        name: "fourth.txt".into(),
                        path: fourth_path.to_string_lossy().into_owned(),
                        is_image: false,
                    }],
                },
                prepared: PreparedSend::from_stored("synthetic E".into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        *fake.busy.lock().unwrap() = true;
        *svc.before_priority_port.lock().unwrap() = Some(Arc::new(move |stage| {
            if stage == "stop" {
                std::fs::remove_file(&fourth_path).unwrap();
            }
        }));
        let operation = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "priority-E".into(),
                    item_id: fourth.item_id,
                    expected_version: fourth.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Failed
        );
        assert!(!fake.receipts.lock().unwrap().contains_key("stopped:A"));
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn busy_enqueue_emits_zero_upstream_frames_and_idle_fifo_waits() {
        let fake = Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(true),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        });
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), fake.clone(), Arc::new(Gate));
        let key = TargetKey {
            session_id: "session".into(),
        };
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        for text in ["B", "C"] {
            svc.enqueue(EnqueueCommand {
                request_id: text.into(),
                actor: actor.clone(),
                session_id: "session".into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: text.into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored(text.into()).unwrap(),
                edited_from: None,
            })
            .await
            .unwrap();
        }
        // C-3：忙碌且无 `sourceCommandId` → 不可归因前序，必须持久阻塞。
        assert_eq!(
            queued_evidence(&store, &key.session_id),
            vec!["unknown:unattributed_active".to_owned(); 2]
        );
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
        assert_eq!(fake.refresh_calls.load(Ordering::SeqCst), 0);
        *fake.busy.lock().unwrap() = false;
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        // D24：宿主只是 idle 不是终态证据——未知前序不得因空闲自动放行。
        assert!(
            fake.sent.lock().unwrap().is_empty(),
            "idle 不得解除未归因前序"
        );
        assert!(
            fake.refresh_calls.load(Ordering::SeqCst) > 0,
            "idle 时仍会刷新目标（但领取必须被前序证据拒绝）"
        );
        // 显式人工核对后队首才派发。
        let reviewed = store.view(&actor, &key).unwrap();
        svc.resume(&actor, &key, "z03-review-unknown", reviewed.version)
            .await
            .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        let mut view = fake.read(&key, Duration::ZERO).await.unwrap().view;
        view.revision = Some(2);
        view.control
            .as_mut()
            .unwrap()
            .active_works
            .push(ActiveWork {
                source_command_id: Some("B-input".into()),
                kind: "primaryTurn".into(),
                foreground_execution_id: Some("B-execution".into()),
            });
        svc.on_session(&view);
        fake.revision.store(2, Ordering::SeqCst);
        let mut missing = view.clone();
        missing.control.as_mut().unwrap().active_works[0].source_command_id = None;
        missing.revision = Some(3);
        svc.on_session(&missing);
        fake.revision.store(3, Ordering::SeqCst);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        view.control.as_mut().unwrap().active_works.clear();
        view.revision = Some(3);
        view.execution_terminal = Some(ExecutionTerminal {
            input_id: "another-input".into(),
            result_type: "success".into(),
            revision: 3,
        });
        svc.on_session(&view);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        view.execution_terminal = Some(ExecutionTerminal {
            input_id: "B-input".into(),
            result_type: "success".into(),
            revision: 4,
        });
        view.revision = Some(4);
        fake.revision.store(4, Ordering::SeqCst);
        let mut old_generation = view.clone();
        old_generation.generation = 0;
        svc.on_session(&old_generation);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        let mut other_session = view.clone();
        other_session.session_id = "other".into();
        svc.on_session(&other_session);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        svc.on_session(&view);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B", "C"]);
    }

    /// **z03 / C-3**：无可信快照的入队在**同进程**与**重开 SQLite**两条路径上
    /// 都不得自动出站；证据必须是 `unknown:no_trusted_snapshot`，暂停如实保留。
    #[tokio::test]
    async fn z03_enqueue_without_trusted_snapshot_never_dispatches_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("z03-no-snapshot.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            crate::database::schema::init(&conn).unwrap();
            crate::database::migration::migrate(&conn).unwrap();
            SqlLocalQueueStore::new(DeviceStore::Owned(Arc::new(Mutex::new(conn))))
        };
        let fake = d23_fake();
        // 未绑定：入队既没有已发布视图，也读不到新鲜视图。
        fake.bound.store(false, Ordering::SeqCst);
        let host = D23TurnHost::new(fake.clone());
        let key = TargetKey {
            session_id: "z03-no-snapshot".into(),
        };
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let store = open();
        {
            let svc = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
            enqueue_text(&svc, &key, "B").await;
        }
        assert_eq!(
            queued_evidence(&store, &key.session_id),
            vec!["unknown:no_trusted_snapshot".to_owned()],
            "无可信快照必须持久为未知，不得与已证空闲共用标记"
        );
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.pause_reason.as_deref(), Some("previous_turn_unknown"));

        // 同进程：宿主变可用、显式空闲后仍不得自动出站（纯 idle 不是终态证据）。
        fake.bound.store(true, Ordering::SeqCst);
        host.set_turn(vec![], 1);
        let svc = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        assert!(
            fake.sent.lock().unwrap().is_empty(),
            "无证入队即使宿主空闲也不得出站"
        );

        // 重启（同一 DB 重开 + 新 service + recover）：证据与暂停原样，零出站。
        let reopened = open();
        let restarted = ZcodeQueueService::new(reopened.clone(), host, Arc::new(Gate));
        restarted.recover().await.unwrap();
        for _ in 0..3 {
            restarted.flush_one(&key).await.unwrap();
        }
        assert!(
            fake.sent.lock().unwrap().is_empty(),
            "重启后无证入队仍零出站"
        );
        assert_eq!(
            queued_evidence(&reopened, &key.session_id),
            vec!["unknown:no_trusted_snapshot".to_owned()],
            "重启不得改写持久证据"
        );
        let view = reopened.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.pause_reason.as_deref(), Some("previous_turn_unknown"));
    }

    /// **z03**：已证空闲入队写 `none` 且只派队首一条；第二条等队首回合结束。
    #[tokio::test]
    async fn z03_proven_idle_enqueue_dispatches_one_fifo_head() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
        let key = TargetKey {
            session_id: "z03-proven-idle".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        assert_eq!(
            queued_evidence(&store, &key.session_id),
            vec!["none".to_owned(); 2],
            "已证空闲入队必须持久为可放行的 none"
        );
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"], "只派队首一条");
        for _ in 0..2 {
            svc.flush_one(&key).await.unwrap();
        }
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["B"],
            "队首回合未结束，C 不得超车"
        );
    }

    // ==== D24（T13-Z）：A→B→C 顺序向量、插队边界与迟到回执 ====
    // 本组用例只经服务层公开路径驱动（`flush_one`/`prioritize`/`recover`），
    // 断言的是**实际出站正文序列**与账本状态，不把「行消失」当成功证据。
    // 宿主能力/回合终态由 `D23TurnHost` 脚本化：真实 ZCode 宿主的可确认自然终态
    // 仍属未验证项（报告如实标注），此处只锁 Tuvis 侧判据。

    fn d23_fake() -> Arc<Fake> {
        Arc::new(Fake {
            sent: Mutex::new(vec![]),
            busy: Mutex::new(false),
            lock: Arc::new(tokio::sync::Mutex::new(())),
            receipts: Mutex::new(std::collections::BTreeMap::new()),
            terminal_after_send: AtomicBool::new(false),
            delivery: SendDelivery::StartNow,
            changed_path_after_send: AtomicBool::new(false),
            revision: std::sync::atomic::AtomicU64::new(1),
            bound: AtomicBool::new(true),
            refresh_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_calls: std::sync::atomic::AtomicUsize::new(0),
            activate_failures: std::sync::atomic::AtomicUsize::new(0),
            identity: None,
            blocked_session: AtomicBool::new(false),
            read_calls: std::sync::atomic::AtomicUsize::new(0),
            read_failures: std::sync::atomic::AtomicUsize::new(0),
            refresh_failures: std::sync::atomic::AtomicUsize::new(0),
            send_failure: Mutex::new(None),
        })
    }

    fn turn_work(source_input: &str, execution: &str) -> ActiveWork {
        ActiveWork {
            source_command_id: Some(source_input.into()),
            kind: "primaryTurn".into(),
            foreground_execution_id: Some(execution.into()),
        }
    }

    async fn enqueue_text(svc: &ZcodeQueueService, key: &TargetKey, text: &str) -> EnqueueReceipt {
        svc.enqueue(EnqueueCommand {
            request_id: text.into(),
            actor: QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            },
            session_id: key.session_id.clone(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            draft: QueueDraft {
                text: text.into(),
                attachments: vec![],
            },
            prepared: PreparedSend::from_stored(text.into()).unwrap(),
            edited_from: None,
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn c02_enqueue_running_predecessor_survives_reopen_without_worker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.sqlite");
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            crate::database::schema::init(&conn).unwrap();
            crate::database::migration::migrate(&conn).unwrap();
            SqlLocalQueueStore::new(DeviceStore::Owned(Arc::new(Mutex::new(conn))))
        };
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let key = TargetKey {
            session_id: "c02-session".into(),
        };
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        host.set_turn(vec![turn_work("A-input", "A-execution")], 1);
        {
            let svc = ZcodeQueueService::new(open(), host.clone(), Arc::new(Gate));
            enqueue_text(&svc, &key, "B").await;
        }
        host.set_turn(vec![], 2);
        let store = open();
        let restarted = ZcodeQueueService::new(store.clone(), host, Arc::new(Gate));
        restarted.recover().await.unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(queued_previews(&view), vec!["B"]);
        assert!(!view.auto_drain, "缺失前序终态必须持久阻塞");
        assert!(view.pause_reason.is_some());
        restarted.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn c02_b2_failed_and_cancelled_stay_blocked() {
        for result in ["failed", "cancelled"] {
            let fake = d23_fake();
            let host = D23TurnHost::new(fake.clone());
            let store = SqlLocalQueueStore::new(DeviceStore::memory());
            let key = TargetKey {
                session_id: format!("c02-{result}"),
            };
            let actor = QueueActor {
                device_id: "d".into(),
                device_name: "phone".into(),
            };
            host.set_turn(vec![turn_work("A-input", "A-execution")], 1);
            let svc = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
            enqueue_text(&svc, &key, "B").await;
            host.set_terminal_result("A-input", 2, result);
            svc.flush_one(&key).await.unwrap();
            assert!(!store.view(&actor, &key).unwrap().auto_drain);
            assert!(fake.sent.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn c02_b3_unrelated_success_stays_blocked() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let key = TargetKey {
            session_id: "c02-unrelated".into(),
        };
        host.set_turn(vec![turn_work("A-input", "A-execution")], 1);
        let svc = ZcodeQueueService::new(store, host.clone(), Arc::new(Gate));
        enqueue_text(&svc, &key, "B").await;
        host.set_terminal_result("other-input", 2, "success");
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn c02_b4_legacy_missing_evidence_is_unknown() {
        let host = D23TurnHost::new(d23_fake());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let key = TargetKey {
            session_id: "c02-legacy".into(),
        };
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let svc = ZcodeQueueService::new(store.clone(), host, Arc::new(Gate));
        enqueue_text(&svc, &key, "B").await;
        store.with_test_conn(|conn| {
            conn.execute("UPDATE zcode_send_queue SET predecessor_evidence=NULL", [])
                .unwrap();
        });
        svc.recover().await.unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.pause_reason.as_deref(), Some("previous_turn_unknown"));
    }

    #[tokio::test]
    async fn c02_b4_legacy_direct_claim_is_blocked() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let key = TargetKey {
            session_id: "c02-legacy-direct".into(),
        };
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let svc = ZcodeQueueService::new(store.clone(), host, Arc::new(Gate));
        enqueue_text(&svc, &key, "B").await;
        store.with_test_conn(|conn| {
            conn.execute("UPDATE zcode_send_queue SET predecessor_evidence=NULL", [])
                .unwrap();
        });
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.pause_reason.as_deref(), Some("previous_turn_unknown"));
    }

    #[tokio::test]
    async fn c02_b5_matching_success_dispatches_once() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let key = TargetKey {
            session_id: "c02-success".into(),
        };
        host.set_turn(vec![turn_work("A-input", "A-execution")], 1);
        let svc = ZcodeQueueService::new(store, host.clone(), Arc::new(Gate));
        enqueue_text(&svc, &key, "B").await;
        host.set_terminal_result("A-input", 2, "success");
        svc.flush_one(&key).await.unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
    }

    #[tokio::test]
    async fn c02_b6_database_error_rolls_back_enqueue() {
        let host = D23TurnHost::new(d23_fake());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let key = TargetKey {
            session_id: "c02-rollback".into(),
        };
        host.set_turn(vec![turn_work("A-input", "A-execution")], 1);
        store.with_test_conn(|conn| conn.execute_batch("CREATE TRIGGER c02_fail BEFORE UPDATE OF predecessor_evidence ON zcode_send_queue BEGIN SELECT RAISE(ABORT, 'failure'); END;").unwrap());
        let svc = ZcodeQueueService::new(store.clone(), host, Arc::new(Gate));
        let result = svc
            .enqueue(EnqueueCommand {
                request_id: "B".into(),
                actor: QueueActor {
                    device_id: "d".into(),
                    device_name: "phone".into(),
                },
                session_id: key.session_id.clone(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                draft: QueueDraft {
                    text: "B".into(),
                    attachments: vec![],
                },
                prepared: PreparedSend::from_stored("B".into()).unwrap(),
                edited_from: None,
            })
            .await;
        assert!(result.is_err());
        store.with_test_conn(|conn| {
            let count: i64 = conn.query_row("SELECT (SELECT count(*) FROM zcode_send_queue) + (SELECT count(*) FROM zcode_queue_state)", [], |r| r.get(0)).unwrap();
            assert_eq!(count, 0);
        });
    }

    fn queued_previews(view: &LocalQueueView) -> Vec<String> {
        view.items
            .iter()
            .filter(|item| item.state == QueueItemState::Queued)
            .map(|item| item.text_preview.clone())
            .collect()
    }

    /// 队列项持久前序证据（按 seq 顺序；只读生产列，不经过任何 service 状态）。
    fn queued_evidence(store: &SqlLocalQueueStore, session_id: &str) -> Vec<String> {
        store.with_test_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT coalesce(predecessor_evidence,'<null>') FROM zcode_send_queue WHERE session_id=?1 AND state='queued' ORDER BY seq")
                .unwrap();
            let rows = stmt
                .query_map([session_id], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rows
        })
    }

    /// D24 测试宿主：在 `Fake` 的数据面上脚本化 control / 回合终态 / 能力，并把
    /// 发送回执的 inputId 按正文命名（A2 → A2-input、B → B-input、C → C-input），
    /// 用于精确断言「终态只对位到它自己那条发送」。
    struct D23TurnHost {
        inner: Arc<Fake>,
        revision: std::sync::atomic::AtomicU64,
        active: Mutex<Vec<ActiveWork>>,
        terminal: Mutex<Option<ExecutionTerminal>>,
        interrupt_enabled: AtomicBool,
        send_enabled: AtomicBool,
        send_attempts: std::sync::atomic::AtomicUsize,
        stops: Mutex<Vec<String>>,
    }

    impl D23TurnHost {
        fn new(inner: Arc<Fake>) -> Arc<Self> {
            Arc::new(Self {
                inner,
                revision: std::sync::atomic::AtomicU64::new(1),
                active: Mutex::new(vec![]),
                terminal: Mutex::new(None),
                interrupt_enabled: AtomicBool::new(true),
                send_enabled: AtomicBool::new(true),
                send_attempts: std::sync::atomic::AtomicUsize::new(0),
                stops: Mutex::new(vec![]),
            })
        }
        fn set_turn(&self, active: Vec<ActiveWork>, revision: u64) {
            *self.active.lock().unwrap() = active;
            *self.terminal.lock().unwrap() = None;
            self.revision.store(revision, Ordering::SeqCst);
        }
        fn set_terminal(&self, input_id: &str, revision: u64) {
            *self.active.lock().unwrap() = vec![];
            *self.terminal.lock().unwrap() = Some(ExecutionTerminal {
                input_id: input_id.into(),
                result_type: "success".into(),
                revision,
            });
            self.revision.store(revision, Ordering::SeqCst);
        }
        fn set_terminal_result(&self, input_id: &str, revision: u64, result_type: &str) {
            *self.active.lock().unwrap() = vec![];
            *self.terminal.lock().unwrap() = Some(ExecutionTerminal {
                input_id: input_id.into(),
                result_type: result_type.into(),
                revision,
            });
            self.revision.store(revision, Ordering::SeqCst);
        }
    }

    impl QueueHostPort for D23TurnHost {
        fn session_lock(&self, key: &TargetKey) -> Arc<tokio::sync::Mutex<()>> {
            self.inner.session_lock(key)
        }
        fn enqueue_snapshot(&self, key: &TargetKey) -> Option<SessionView> {
            if !self.inner.bound.load(Ordering::SeqCst) {
                return None;
            }
            Some(SessionView {
                session_id: key.session_id.clone(),
                generation: 1,
                revision: Some(self.revision.load(Ordering::SeqCst)),
                ready: true,
                pending: vec![],
                control: Some(ControlView {
                    active_works: self.active.lock().unwrap().clone(),
                }),
                selection: None,
                capabilities: CapabilityView::default(),
                queue: QueueView::default(),
                execution_terminal: self.terminal.lock().unwrap().clone(),
                input_routing: None,
            })
        }
        fn read<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
            Box::pin(async move {
                let mut bound = self.inner.read(key, timeout).await?;
                bound.view.revision = Some(self.revision.load(Ordering::SeqCst));
                bound.view.control = Some(ControlView {
                    active_works: self.active.lock().unwrap().clone(),
                });
                bound.view.execution_terminal = self.terminal.lock().unwrap().clone();
                bound.view.capabilities.send.enabled = self.send_enabled.load(Ordering::SeqCst);
                bound.view.capabilities.interrupt.enabled =
                    self.interrupt_enabled.load(Ordering::SeqCst);
                Ok(bound)
            })
        }
        fn refresh_target<'a>(
            &'a self,
            key: &'a TargetKey,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<BoundTarget>> {
            self.inner.refresh_target(key, timeout)
        }
        fn send_prepared<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            body: &'a PreparedSend,
            held: Option<&'a HeldQueueChoice>,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            self.send_attempts.fetch_add(1, Ordering::SeqCst);
            let input_id = format!("{}-input", body.wire_text());
            Box::pin(async move {
                let mut receipt = self.inner.send_prepared(ctx, target, body, held).await?;
                if let Some(admission) = receipt.send_admission.as_mut() {
                    admission.input_id = input_id;
                }
                Ok(receipt)
            })
        }
        fn stop<'a>(
            &'a self,
            ctx: &'a ActionContext,
            target: &'a BoundTarget,
            execution: &'a str,
        ) -> BoxFuture<'a, super::super::super::command::PreparedResult<ActionReceipt>> {
            Box::pin(async move {
                self.stops.lock().unwrap().push(execution.to_owned());
                let receipt = self.inner.stop(ctx, target, execution).await?;
                // 停止确认即当前回合结束：control 清空、revision 前进。
                *self.active.lock().unwrap() = vec![];
                self.revision.fetch_add(1, Ordering::SeqCst);
                Ok(receipt)
            })
        }
        fn receipt<'a>(
            &'a self,
            action: &'a str,
            device: &'a str,
        ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
            self.inner.receipt(action, device)
        }
    }

    async fn r03r7_zcode_terminal_relay(result_type: &str, session_id: &str, pause_reason: &str) {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "r03r7-phone".into(),
        };
        let key = TargetKey {
            session_id: session_id.into(),
        };
        enqueue_text(&svc, &key, "A").await;
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A"]);
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        *host.active.lock().unwrap() = vec![turn_work("A-input", "A")];
        host.revision.store(2, Ordering::SeqCst);
        host.set_terminal_result("A-input", 3, result_type);
        svc.flush_one(&key).await.unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
        assert_eq!(view.pause_reason.as_deref(), Some(pause_reason));
        assert!(!view.auto_drain);
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["A"],
            "{result_type} 不得自动派 B/C"
        );
        let terminal_result: Option<String> = store.with_test_conn(|conn| {
            conn.query_row(
                "SELECT result_type FROM zcode_send_queue WHERE session_id=?1 AND state='accepted' ORDER BY seq LIMIT 1",
                [&key.session_id], |row| row.get::<_, Option<String>>(0),
            ).unwrap()
        });
        assert_eq!(terminal_result.as_deref(), Some(result_type));
        svc.resume(&actor, &key, "r03r7-explicit-resume", view.version)
            .await
            .unwrap();
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A", "B"]);
    }

    #[tokio::test]
    async fn r03r7_zcode_cancelled_terminal_keeps_relay_paused() {
        r03r7_zcode_terminal_relay(
            "cancelled",
            "r03r7-zcode-cancelled-session",
            "previous_turn_cancelled",
        )
        .await;
    }

    #[tokio::test]
    async fn r03r7_zcode_failed_terminal_keeps_relay_paused() {
        r03r7_zcode_terminal_relay(
            "failed",
            "r03r7-zcode-failed-session",
            "previous_turn_failed",
        )
        .await;
    }

    #[tokio::test]
    async fn r03r7_zcode_success_terminal_releases_relay() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "r03r7-phone".into(),
        };
        let key = TargetKey {
            session_id: "r03r7-zcode-success-session".into(),
        };
        enqueue_text(&svc, &key, "A").await;
        svc.flush_one(&key).await.unwrap();
        enqueue_text(&svc, &key, "B").await;
        host.set_turn(vec![turn_work("A-input", "A")], 2);
        host.set_terminal_result("A-input", 3, "success");
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A", "B"]);
        let view = store.view(&actor, &key).unwrap();
        assert!(view.auto_drain);
        assert_eq!(view.pause_reason, None);
        assert!(view.items.is_empty());
        let result: Option<String> =
            store.with_test_conn(|conn| {
                conn.query_row(
                "SELECT result_type FROM zcode_send_queue WHERE session_id=?1 AND state='accepted'",
                [&key.session_id], |row| row.get::<_, Option<String>>(0),
            ).unwrap()
            });
        assert_eq!(result.as_deref(), Some("success"));
    }

    #[tokio::test]
    async fn r03r7_zcode_result_type_survives_restart() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "r03r7-phone".into(),
        };
        let key = TargetKey {
            session_id: "r03r7-zcode-restart-session".into(),
        };
        enqueue_text(&svc, &key, "A").await;
        svc.flush_one(&key).await.unwrap();
        enqueue_text(&svc, &key, "B").await;
        host.set_turn(vec![turn_work("A-input", "A")], 2);
        host.set_terminal_result("A-input", 3, "cancelled");
        svc.flush_one(&key).await.unwrap();
        let before = store.view(&actor, &key).unwrap();
        assert!(!before.auto_drain);
        assert_eq!(
            before.pause_reason.as_deref(),
            Some("previous_turn_cancelled")
        );

        let restarted = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
        restarted.recover().await.unwrap();
        let after = store.view(&actor, &key).unwrap();
        assert!(!after.auto_drain, "重启后仍须暂停，不得退化为统一 terminal");
        assert_eq!(
            after.pause_reason.as_deref(),
            Some("previous_turn_cancelled")
        );
        assert_eq!(queued_previews(&after), vec!["B"]);
        let persisted: Option<String> =
            store.with_test_conn(|conn| {
                conn.query_row(
                "SELECT result_type FROM zcode_send_queue WHERE session_id=?1 AND state='accepted'",
                [&key.session_id], |row| row.get::<_, Option<String>>(0),
            ).unwrap()
            });
        assert_eq!(persisted.as_deref(), Some("cancelled"));
        for _ in 0..2 {
            restarted.flush_one(&key).await.unwrap();
        }
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A"]);
    }

    #[tokio::test]
    async fn r03r7_zcode_legacy_terminal_unknown_zero_send_after_two_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r03r7-legacy.sqlite");
        let session = "r03r7-zcode-legacy-unknown";
        let key = TargetKey {
            session_id: session.into(),
        };
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "r03r7-phone".into(),
        };
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            crate::database::schema::init(&conn).unwrap();
            for column in [
                "result_type",
                "previous_turn_active",
                "previous_turn_terminal",
                "previous_turn_reviewed",
            ] {
                let exists: i64 = conn
                    .query_row(
                        "SELECT count(*) FROM pragma_table_info('zcode_send_queue') WHERE name=?1 UNION ALL SELECT count(*) FROM pragma_table_info('zcode_queue_state') WHERE name=?1",
                        [column],
                        |row| row.get(0),
                    )
                    .unwrap();
                let table = if column == "result_type" {
                    "zcode_send_queue"
                } else {
                    "zcode_queue_state"
                };
                let present: i64 = conn
                    .query_row(
                        &format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name=?1"),
                        [column],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert!(exists == 0 || present != 0);
                if present != 0 {
                    conn.execute(&format!("ALTER TABLE {table} DROP COLUMN {column}"), [])
                        .unwrap();
                }
            }
            let target = BoundTarget {
                session_id: session.into(),
                workspace_path: "/synthetic".into(),
                workspace_identity: None,
                workspace_key: "/synthetic".into(),
                generation: 1,
                bridge_generation: None,
                binding_lease: None,
            };
            let dispatch_target =
                serde_json::to_string(&(target, None::<u64>)).expect("legacy target");
            let receipt = serde_json::json!({
                "actionId": "legacy-action",
                "sessionId": session,
                "generation": 1,
                "state": "accepted",
                "sendAdmission": {"delivery": "startNow", "inputId": "legacy-host-input"},
                "_queueTerminal": true
            })
            .to_string();
            conn.execute(
                "INSERT INTO zcode_send_queue(request_id,item_id,payload_hash,device_id,session_id,device_name,workspace_path,prepared,receipt_queue_version,receipt_position,created_at,state,item_version,dispatch_action_id,dispatch_target,receipt) VALUES ('legacy-request','legacy-item','hash','d',?1,'phone','/synthetic','',1,1,1,'accepted',2,'legacy-action',?2,?3)",
                rusqlite::params![session, dispatch_target, receipt],
            )
            .unwrap();
        }
        let open = || {
            let conn = rusqlite::Connection::open(&path).unwrap();
            crate::database::schema::init(&conn).unwrap();
            crate::database::migration::migrate(&conn).unwrap();
            let db = DeviceStore::Owned(std::sync::Arc::new(std::sync::Mutex::new(conn)));
            let store = SqlLocalQueueStore::new(db.clone());
            (store, db)
        };
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let (store, db) = open();
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        svc.recover().await.unwrap();
        svc.flush_one(&key).await.unwrap();
        let first_outbound = fake.sent.lock().unwrap().clone();
        let first_view = store.view(&actor, &key).unwrap();
        drop(svc);
        drop(store);
        drop(db);

        let (reopened, reopened_db) = open();
        let restarted = Arc::new(ZcodeQueueService::new(
            reopened.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        restarted.recover().await.unwrap();
        restarted.flush_one(&key).await.unwrap();
        let second_outbound = fake.sent.lock().unwrap().clone();
        let second_view = reopened.view(&actor, &key).unwrap();
        assert_eq!(
            vec![first_outbound, second_outbound],
            vec![Vec::<String>::new(), Vec::<String>::new()],
            "旧 _queueTerminal=true 缺 result_type 必须在两次重启后仍零出站"
        );
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 0);
        assert_eq!(
            first_view.pause_reason.as_deref(),
            Some("previous_turn_unknown")
        );
        assert!(!first_view.auto_drain);
        assert_eq!(second_view.pause_reason, first_view.pause_reason);
        assert_eq!(second_view.version, first_view.version, "恢复必须幂等");
        assert!(!second_view.auto_drain);
        assert_eq!(queued_previews(&second_view), vec!["B", "C"]);
        let (result_type, terminal, columns): (Option<String>, i64, i64) = reopened
            .with_test_conn(|conn| {
                let result = conn.query_row(
                    "SELECT result_type,coalesce(json_extract(receipt,'$._queueTerminal'),0) FROM zcode_send_queue WHERE item_id='legacy-item'",
                    [],
                    |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?)),
                ).unwrap();
                let columns = conn.query_row(
                    "SELECT (SELECT count(*) FROM pragma_table_info('zcode_send_queue') WHERE name='result_type') + (SELECT count(*) FROM pragma_table_info('zcode_queue_state') WHERE name IN ('previous_turn_active','previous_turn_terminal','previous_turn_reviewed'))",
                    [],
                    |row| row.get::<_, i64>(0),
                ).unwrap();
                (result.0, result.1, columns)
            });
        assert_eq!(result_type, None, "缺事实不得补造 success");
        assert_eq!(terminal, 1);
        assert_eq!(columns, 4, "迁移必须恰好补齐结果、前序与核对关联列");
        drop(restarted);
        drop(reopened);
        drop(reopened_db);
    }

    async fn r03r7_zcode_host_local_non_success(result_type: Option<&str>, pause_reason: &str) {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "r03r7-phone".into(),
        };
        let key = TargetKey {
            session_id: format!("r03r7-host-local-{}", result_type.unwrap_or("unknown")),
        };
        enqueue_text(&svc, &key, "B").await;
        let selected = enqueue_text(&svc, &key, "C").await;
        host.set_turn(vec![turn_work("host-A-input", "host-A-execution")], 2);
        let active = host.read(&key, Duration::ZERO).await.unwrap().view;
        svc.on_session(&active);
        match result_type {
            Some(result) => host.set_terminal_result("host-A-input", 3, result),
            None => host.set_turn(vec![], 3),
        }
        let settled = host.read(&key, Duration::ZERO).await.unwrap().view;
        svc.on_session(&settled);
        for _ in 0..2 {
            svc.flush_one(&key).await.unwrap();
        }
        let before = store.view(&actor, &key).unwrap();
        assert_eq!(
            *fake.sent.lock().unwrap(),
            Vec::<String>::new(),
            "宿主本地 A 非本地队列写入，非成功/未知不得派 B/C"
        );
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 0);
        assert!(!before.auto_drain);
        assert_eq!(before.pause_reason.as_deref(), Some(pause_reason));
        assert_eq!(queued_previews(&before), vec!["B", "C"]);
        assert!(store.blocks_legacy_send(&key).unwrap());

        let restarted = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        restarted.recover().await.unwrap();
        restarted.flush_one(&key).await.unwrap();
        let after = store.view(&actor, &key).unwrap();
        assert_eq!(after.pause_reason, before.pause_reason);
        assert!(!after.auto_drain);
        assert_eq!(queued_previews(&after), vec!["B", "C"]);
        assert!(fake.sent.lock().unwrap().is_empty());
        let (active_fact, terminal_fact): (Option<String>, Option<String>) = store
            .with_test_conn(|conn| {
                conn.query_row(
                    "SELECT previous_turn_active,previous_turn_terminal FROM zcode_queue_state WHERE session_id=?1",
                    [&key.session_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap()
            });
        let binding = terminal_fact.or(active_fact);
        assert!(
            binding
                .as_deref()
                .is_some_and(|fact| fact.contains("host-A-input")),
            "必须留下宿主本地实际前序关联，而非靠远程 UI 猜测"
        );

        if result_type == Some("failed") {
            let error = restarted
                .prioritize(
                    &actor,
                    super::super::types::PriorityCommand {
                        request_id: "host-local-failed-priority".into(),
                        item_id: selected.item_id,
                        expected_version: selected.item_version,
                        confirm_stop: false,
                        expected_execution_id: None,
                        held_queue: None,
                    },
                )
                .await
                .err()
                .unwrap();
            assert_eq!(error.code, codes::QUEUE_REVIEW_REQUIRED);
            assert!(host.stops.lock().unwrap().is_empty());
            assert!(fake.sent.lock().unwrap().is_empty());
            assert_eq!(
                queued_previews(&store.view(&actor, &key).unwrap()),
                vec!["B", "C"]
            );
        }
        if result_type == Some("cancelled") {
            restarted
                .resume(&actor, &key, "host-local-explicit-resume", after.version)
                .await
                .unwrap();
            restarted.flush_one(&key).await.unwrap();
            assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
            assert_eq!(host.send_attempts.load(Ordering::SeqCst), 1);
            assert_eq!(
                queued_previews(&store.view(&actor, &key).unwrap()),
                vec!["C"]
            );
        }
    }

    #[tokio::test]
    async fn r03r7_zcode_host_local_failed_never_relays_or_jumps() {
        r03r7_zcode_host_local_non_success(Some("failed"), "previous_turn_failed").await;
    }

    #[tokio::test]
    async fn r03r7_zcode_host_local_cancelled_needs_explicit_resume() {
        r03r7_zcode_host_local_non_success(Some("cancelled"), "previous_turn_cancelled").await;
    }

    #[tokio::test]
    async fn r03r7_zcode_host_local_unknown_never_relays() {
        r03r7_zcode_host_local_non_success(None, "previous_turn_unknown").await;
    }

    #[tokio::test]
    async fn r03r7_zcode_host_local_success_dispatches_only_one() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "r03r7-phone".into(),
        };
        let key = TargetKey {
            session_id: "r03r7-host-local-success".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        host.set_turn(vec![turn_work("host-A-input", "host-A-execution")], 2);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        host.set_terminal_result("host-A-input", 3, "success");
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 1);
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["C"]
        );
        let terminal_fact: Option<String> = store.with_test_conn(|conn| {
            conn.query_row(
                "SELECT previous_turn_terminal FROM zcode_queue_state WHERE session_id=?1",
                [&key.session_id],
                |row| row.get(0),
            )
            .unwrap()
        });
        assert!(terminal_fact
            .as_deref()
            .is_some_and(|fact| fact.contains("host-A-input")));

        let restarted = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        restarted.recover().await.unwrap();
        restarted.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 1);
        let after = store.view(&actor, &key).unwrap();
        assert_eq!(after.pause_reason.as_deref(), Some("unconfirmed"));
        assert_eq!(queued_previews(&after), vec!["C"]);
    }

    // ==== C02：首次入队时已在运行的宿主回合必须成为 B 的前序（T13-Z）====
    //
    // 缺陷形状：宿主 A 先运行，之后才把首条 B 入队。旧实现里 flush 在「非空闲」
    // 早退之前不观察宿主，previous_turn_active 始终为空——重启后首帧 idle 无 A
    // 终态时无法识别「A 丢终态」，任何迟到 success（旧结果/宿主本地新回合）都能
    // 放行 B。本用例按真实时序驱动，不先入队再补跑 A 活动帧。
    #[tokio::test]
    async fn c02_first_enqueue_binds_running_host_a_across_restart() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "c02-phone".into(),
        };
        let key = TargetKey {
            session_id: "c02-host-running".into(),
        };

        // 1. 宿主 A 在首次入队前已经运行：ready、r1、primaryTurn(A-input/A-exec)、
        //    官方队列为空且 known、autoDrain 默认开启。
        host.set_turn(vec![turn_work("A-input", "A-exec")], 1);

        // 2. 首条 B（普通 send）入队，另排尾项 C 便于验证只发队首一条。
        let svc = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        svc.flush_one(&key).await.unwrap();

        // 早退也必须先持久化 A 的运行前序，并暂停自动接力。
        let after_enqueue = store.view(&actor, &key).unwrap();
        assert_eq!(queued_previews(&after_enqueue), vec!["B", "C"]);
        assert!(!after_enqueue.auto_drain);
        assert_eq!(
            after_enqueue.pause_reason.as_deref(),
            Some("previous_turn_running"),
            "首次入队观测到运行中的宿主 A 必须暂停接力"
        );
        let (active_raw, terminal_raw): (Option<String>, Option<String>) =
            store.with_test_conn(|conn| {
                conn.query_row(
                    "SELECT previous_turn_active,previous_turn_terminal FROM zcode_queue_state WHERE session_id=?1",
                    [&key.session_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap()
            });
        let active: super::super::types::ExecutionObservation =
            serde_json::from_str(&active_raw.expect("首次入队必须持久化宿主前序"))
                .expect("前序观察必须是合法 JSON");
        assert_eq!(active.input_id, "A-input");
        assert_eq!(active.execution_id.as_deref(), Some("A-exec"));
        assert_eq!(active.revision, 1);
        assert!(!active.terminal);
        assert_eq!(terminal_raw, None, "A 未结束时不得伪造终态事实");
        assert!(fake.sent.lock().unwrap().is_empty(), "A 运行中不得派发 B/C");
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 0);

        // 3. 用同一 DB 重建服务（模拟重启）：首帧 A 不在场、无终态、revision 前进。
        host.set_turn(vec![], 2);
        let restarted = ZcodeQueueService::new(store.clone(), host.clone(), Arc::new(Gate));
        restarted.recover().await.unwrap();

        // 4. 首帧 idle 但无 A 的终态：必须收口 previous_turn_unknown，零自动出站。
        restarted.flush_one(&key).await.unwrap();
        let after_restart = store.view(&actor, &key).unwrap();
        assert_eq!(queued_previews(&after_restart), vec!["B", "C"]);
        assert!(!after_restart.auto_drain);
        assert_eq!(
            after_restart.pause_reason.as_deref(),
            Some("previous_turn_unknown"),
            "A 消失且无终态必须按未知收口，不能当成成功放行"
        );
        assert!(
            fake.sent.lock().unwrap().is_empty(),
            "未知前序必须零自动出站"
        );
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 0);

        // 5. 同一 A 的 success 终态到达（r3，idle）：只派队首 B 一次，尾项 C 等待
        //    B 自己的回合，不被连带派发。
        host.set_terminal_result("A-input", 3, "success");
        restarted.flush_one(&key).await.unwrap();
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["B"],
            "确证同一 A 成功后必须恰好派发队首 B"
        );
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 1);
        let after_success = store.view(&actor, &key).unwrap();
        assert_eq!(queued_previews(&after_success), vec!["C"]);
        let b_state: String = store.with_test_conn(|conn| {
            conn.query_row(
                "SELECT state FROM zcode_send_queue WHERE session_id=?1 AND request_id='B' ORDER BY seq LIMIT 1",
                [&key.session_id],
                |row| row.get(0),
            )
            .unwrap()
        });
        assert_eq!(b_state, "accepted", "B 必须落成 accepted 命令账");
        restarted.flush_one(&key).await.unwrap();
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["B"],
            "B 自己的回合未结束前不得连带派发 C"
        );
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 1);
    }

    fn r03r7_review_setup(
        session: &str,
    ) -> (
        Arc<ZcodeQueueService>,
        Arc<D23TurnHost>,
        SqlLocalQueueStore,
        QueueActor,
        TargetKey,
        Arc<Fake>,
    ) {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "r03r7-review".into(),
        };
        let key = TargetKey {
            session_id: session.into(),
        };
        (svc, host, store, actor, key, fake)
    }

    #[tokio::test]
    async fn r03r7_zcode_review_read_failure_without_event_never_relays() {
        let (svc, host, store, actor, key, fake) = r03r7_review_setup("r03r7-review-read");
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        host.set_terminal_result("host-read-A", 3, "failed");
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), Vec::<String>::new());
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.pause_reason.as_deref(), Some("previous_turn_failed"));
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
    }

    #[tokio::test]
    async fn r03r7_zcode_review_new_success_does_not_clear_old_unknown() {
        let (svc, host, store, actor, key, fake) = r03r7_review_setup("r03r7-review-unknown");
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        host.set_turn(vec![turn_work("host-X", "exec-X")], 2);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        host.set_turn(vec![], 3);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        let restarted = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        restarted.recover().await.unwrap();
        host.set_turn(vec![turn_work("host-Y", "exec-Y")], 4);
        restarted.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        host.set_terminal_result("host-Y", 5, "success");
        restarted.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        restarted.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), Vec::<String>::new());
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.pause_reason.as_deref(), Some("previous_turn_unknown"));
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
    }

    #[tokio::test]
    async fn r03r7_zcode_review_priority_cannot_replace_failed_pause() {
        let (svc, host, store, actor, key, fake) = r03r7_review_setup("r03r7-review-priority");
        enqueue_text(&svc, &key, "B").await;
        let selected = enqueue_text(&svc, &key, "C").await;
        host.set_turn(vec![turn_work("host-A", "exec-A")], 2);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        host.set_terminal_result("host-A", 3, "failed");
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        store.pause(&key, "manual", "manual-pause").unwrap();
        host.set_turn(vec![], 4);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "review-failed-priority".into(),
                    item_id: selected.item_id,
                    expected_version: selected.item_version,
                    confirm_stop: false,
                    expected_execution_id: None,
                    held_queue: None,
                },
            )
            .await;
        assert!(result.is_err(), "普通暂停不得覆盖 failed 前序并放行插队");
        assert_eq!(result.err().unwrap().code, codes::QUEUE_REVIEW_REQUIRED);
        assert!(host.stops.lock().unwrap().is_empty());
        assert!(fake.sent.lock().unwrap().is_empty());
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["B", "C"]
        );
    }

    #[tokio::test]
    async fn r03r7_zcode_review_resume_preserves_unrelated_active() {
        let (svc, host, store, actor, key, fake) = r03r7_review_setup("r03r7-review-resume");
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        host.set_turn(vec![turn_work("host-X", "exec-X")], 2);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        host.set_turn(vec![turn_work("host-Y", "exec-Y")], 3);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        host.set_terminal_result("host-X", 4, "failed");
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        let failed = store.view(&actor, &key).unwrap();
        svc.resume(&actor, &key, "review-X-resume", failed.version)
            .await
            .unwrap();
        host.set_turn(vec![], 5);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), Vec::<String>::new());
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.pause_reason.as_deref(), Some("previous_turn_unknown"));
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
    }

    #[tokio::test]
    async fn r03r7_zcode_review_conflicting_terminal_uses_safer_result() {
        let (svc, host, store, actor, key, fake) = r03r7_review_setup("r03r7-review-conflict");
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        host.set_turn(vec![turn_work("host-A", "exec-A")], 2);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        host.set_terminal_result("host-A", 3, "success");
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        host.set_terminal_result("host-A", 3, "failed");
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), Vec::<String>::new());
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(view.pause_reason.as_deref(), Some("previous_turn_failed"));
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
    }

    #[tokio::test]
    async fn r03r7_zcode_review_accepted_failure_blocks_priority_after_pause() {
        let (svc, host, store, actor, key, fake) = r03r7_review_setup("r03r7-review-accepted");
        enqueue_text(&svc, &key, "A").await;
        svc.flush_one(&key).await.unwrap();
        enqueue_text(&svc, &key, "B").await;
        let selected = enqueue_text(&svc, &key, "C").await;
        host.set_turn(vec![turn_work("A-input", "exec-A")], 2);
        host.set_terminal_result("A-input", 3, "failed");
        svc.flush_one(&key).await.unwrap();
        store
            .pause(&key, "manual", "accepted-manual-pause")
            .unwrap();
        host.set_turn(vec![], 4);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "accepted-failed-priority".into(),
                    item_id: selected.item_id,
                    expected_version: selected.item_version,
                    confirm_stop: false,
                    expected_execution_id: None,
                    held_queue: None,
                },
            )
            .await;
        assert!(result.is_err(), "accepted failed 未 resume 不得插队");
        assert_eq!(result.err().unwrap().code, codes::QUEUE_REVIEW_REQUIRED);
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A"]);
        assert!(host.stops.lock().unwrap().is_empty());
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["B", "C"]
        );
    }

    #[tokio::test]
    async fn r03r7_zcode_review_legacy_reviewed_is_not_repaused() {
        let (svc, host, store, actor, key, fake) =
            r03r7_review_setup("r03r7-review-legacy-reviewed");
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        let target = host.read(&key, Duration::ZERO).await.unwrap().target;
        let dispatch_target = serde_json::to_string(&(target, None::<u64>)).unwrap();
        let receipt = serde_json::json!({
            "actionId": "legacy-reviewed-action",
            "sessionId": key.session_id,
            "generation": 1,
            "state": "accepted",
            "sendAdmission": {"delivery": "startNow", "inputId": "legacy-reviewed-input"},
            "_queueTerminal": true,
            "_queueResultReviewed": 1
        })
        .to_string();
        store.with_test_conn(|conn| {
            conn.execute(
                "INSERT INTO zcode_send_queue(request_id,item_id,payload_hash,device_id,session_id,device_name,workspace_path,prepared,receipt_queue_version,receipt_position,created_at,state,item_version,dispatch_action_id,dispatch_target,receipt,result_type) VALUES ('legacy-reviewed-request','legacy-reviewed-item','hash','d',?1,'phone','/synthetic','',1,1,1,'accepted',2,'legacy-reviewed-action',?2,?3,NULL)",
                rusqlite::params![key.session_id, dispatch_target, receipt],
            )
            .unwrap();
        });
        host.set_terminal_result("legacy-reviewed-input", 3, "unknown");
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 1);
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["C"]
        );
    }

    #[tokio::test]
    async fn r03r7_zcode_review_terminal_during_manual_pause_advances_version() {
        let (svc, host, store, actor, key, fake) = r03r7_review_setup("r03r7-review-version");
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        host.set_turn(vec![turn_work("host-A", "exec-A")], 2);
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        store.pause(&key, "manual", "version-manual-pause").unwrap();
        let paused = store.view(&actor, &key).unwrap();
        host.set_terminal_result("host-A", 3, "failed");
        svc.on_session(&host.read(&key, Duration::ZERO).await.unwrap().view);
        let failed = store.view(&actor, &key).unwrap();
        assert!(
            failed.version > paused.version,
            "新失败必须推进知情 CAS 版本"
        );
        let result = svc
            .resume(&actor, &key, "stale-manual-resume", paused.version)
            .await;
        assert!(result.is_err(), "不得用终态前的 queueVersion 核对新失败");
        assert!(fake.sent.lock().unwrap().is_empty());
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["B", "C"]
        );
    }

    /// 共同顺序向量：A 运行中入队 B、C；A 的可确认自然终态只放 B；重复终态/
    /// 轮询/重复消息不放 C；B 新回合的自然终态才放 C 一次。
    #[tokio::test]
    async fn d23_a_natural_terminal_dispatches_only_b_then_b_turn_terminal_dispatches_c() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        // A 由本地队列发出并被宿主受理（A2-input），随后进入运行。
        enqueue_text(&svc, &key, "A2").await;
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A2"]);
        host.set_turn(vec![turn_work("A2-input", "A")], 2);

        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["A2"],
            "A 运行中不得出站 B/C"
        );

        // A 的可确认自然终态（唯一对位 A2-input）只放 B。
        host.set_terminal("A2-input", 3);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A2", "B"]);
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["C"],
            "第一条派发后 C 必须仍在待发"
        );

        // 重复 A 终态（同 revision）、更高 revision 的重复消息与轮询都不得放 C。
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        host.set_terminal("A2-input", 4);
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        let observed = host.read(&key, Duration::ZERO).await.unwrap().view;
        svc.on_session(&observed);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["A2", "B"],
            "重复/迟到的 A 终态不得放 C"
        );
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["C"]
        );

        // B 开启的新回合自然终态 -> 才放 C 一次。
        host.set_terminal("B-input", 5);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A2", "B", "C"]);
        // C 之后的重复 B 终态/轮询不得再出站。
        host.set_terminal("B-input", 6);
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A2", "B", "C"]);
        assert_eq!(
            host.send_attempts.load(Ordering::SeqCst),
            3,
            "每次自然终态至多一条出站"
        );
    }

    /// 重启后：B 已受理但无终态 → 只保留 C 待发并要求人工核对；重启后迟到的
    /// B 回合终态也不得自动接力 C。
    #[tokio::test]
    async fn d23_restart_never_batches_c_and_late_terminal_stays_queued() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        enqueue_text(&svc, &key, "A2").await;
        svc.flush_one(&key).await.unwrap();
        host.set_turn(vec![turn_work("A2-input", "A")], 2);
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        host.set_terminal("A2-input", 3);
        svc.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A2", "B"]);

        // 进程重启：同一账本上重建服务并恢复。
        let restarted = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        restarted.recover().await.unwrap();
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain, "重启后必须暂停等待人工核对");
        assert_eq!(view.pause_reason.as_deref(), Some("unconfirmed"));
        assert_eq!(queued_previews(&view), vec!["C"]);
        for _ in 0..3 {
            restarted.flush_one(&key).await.unwrap();
        }
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A2", "B"]);

        // 重启后迟到的 B 回合终态只作为证据，不自动解除核对/接力 C。
        host.set_terminal("B-input", 5);
        let observed = host.read(&key, Duration::ZERO).await.unwrap().view;
        restarted.on_session(&observed);
        for _ in 0..3 {
            restarted.flush_one(&key).await.unwrap();
        }
        assert_eq!(*fake.sent.lock().unwrap(), vec!["A2", "B"]);
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["C"]
        );
    }

    /// 发送结果未知：条目保留、不自动重试；迟到回执只收敛对应 action，不重发、
    /// 不放 C；人工核对 + 显式继续后才派 C 一次。
    #[tokio::test]
    async fn d23_late_host_receipt_is_attributed_to_b_without_duplicate_or_c() {
        let fake = d23_fake();
        *fake.send_failure.lock().unwrap() = Some((true, "disconnect"));
        let host = D23TurnHost::new(fake.clone());
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        svc.flush_one(&key).await.unwrap();
        assert_eq!(
            host.send_attempts.load(Ordering::SeqCst),
            1,
            "未知是一条已写出的发送，不是可重试的失败"
        );
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B"]);
        let view = store.view(&actor, &key).unwrap();
        assert_eq!(
            view.items
                .iter()
                .find(|item| item.text_preview == "B")
                .unwrap()
                .state,
            QueueItemState::Unknown
        );
        assert!(!view.auto_drain);
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        assert_eq!(
            host.send_attempts.load(Ordering::SeqCst),
            1,
            "unknown 不得借下一次轮询自动重试"
        );

        // 迟到回执：同一 dispatch_action_id 的 Accepted(startNow, B-input)。
        let action_id: String = db.with(|c| {
            c.query_row(
                "SELECT dispatch_action_id FROM zcode_send_queue WHERE request_id='B'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        fake.receipts.lock().unwrap().insert(
            action_id.clone(),
            ActionReceipt {
                action_id: action_id.clone(),
                session_id: key.session_id.clone(),
                generation: 1,
                state: ActionState::Accepted,
                reason_code: None,
                send_admission: Some(SendAdmission {
                    delivery: SendDelivery::StartNow,
                    input_id: "B-input".into(),
                }),
            },
        );
        let restarted = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        restarted.recover().await.unwrap();
        let after = store.view(&actor, &key).unwrap();
        assert!(!after.auto_drain);
        assert_eq!(queued_previews(&after), vec!["C"]);
        for _ in 0..3 {
            restarted.flush_one(&key).await.unwrap();
        }
        assert_eq!(
            *fake.sent.lock().unwrap(),
            vec!["B"],
            "迟到回执不得造成重发，也不得放 C"
        );

        // 人工核对 + 显式继续：才派 C 一次。
        restarted
            .acknowledge_unconfirmed(&actor, &key, &action_id, "review")
            .await
            .unwrap();
        let reviewed = store.view(&actor, &key).unwrap();
        restarted
            .resume(&actor, &key, "resume", reviewed.version)
            .await
            .unwrap();
        restarted.flush_one(&key).await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), vec!["B", "C"]);
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 2);
    }

    /// 发送前失败：条目留在队首、暂停自动派发，重复轮询零重试。
    #[tokio::test]
    async fn d23_failed_send_keeps_item_and_never_auto_retries() {
        let fake = d23_fake();
        *fake.send_failure.lock().unwrap() = Some((false, "send_failed"));
        let host = D23TurnHost::new(fake.clone());
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        svc.flush_one(&key).await.unwrap();
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 1);
        assert!(fake.sent.lock().unwrap().is_empty());
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(view.pause_reason.as_deref(), Some("send_failed"));
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
        for _ in 0..3 {
            svc.flush_one(&key).await.unwrap();
        }
        assert_eq!(
            host.send_attempts.load(Ordering::SeqCst),
            1,
            "失败不得自动重试"
        );
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["B", "C"]
        );
    }

    /// 队列项未待发（dispatching / accepted）不可撤回或编辑，且不产生任何出站。
    #[tokio::test]
    async fn d23_non_pending_item_cannot_be_retracted_or_edited() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        enqueue_text(&svc, &key, "C").await;
        let target = host.read(&key, Duration::ZERO).await.unwrap().target;
        let claim = store
            .claim_next(&key, &target, chrono::Utc::now().timestamp_millis())
            .unwrap()
            .unwrap();
        let b = store
            .view(&actor, &key)
            .unwrap()
            .items
            .into_iter()
            .find(|item| item.text_preview == "B")
            .unwrap();
        assert_eq!(b.state, QueueItemState::Dispatching);
        let retract = ItemCommand {
            request_id: "retract-b".into(),
            item_id: b.item_id.clone(),
            expected_version: b.item_version,
        };
        assert_eq!(
            store.retract(&actor, &retract).err().unwrap().code,
            codes::INVALID_ACTION
        );
        let edit = ItemCommand {
            request_id: "edit-b".into(),
            item_id: b.item_id.clone(),
            expected_version: b.item_version,
        };
        assert_eq!(
            store.edit(&actor, &edit, 2).err().unwrap().code,
            codes::INVALID_ACTION
        );
        let now = chrono::Utc::now().timestamp_millis();
        store
            .settle_dispatch(
                &claim,
                &ActionReceipt {
                    action_id: claim.ctx.action_id.clone(),
                    session_id: key.session_id.clone(),
                    generation: claim.target.generation,
                    state: ActionState::Accepted,
                    reason_code: None,
                    send_admission: Some(SendAdmission {
                        delivery: SendDelivery::StartNow,
                        input_id: "B-input".into(),
                    }),
                },
                now,
            )
            .unwrap();
        let version: u64 = db.with(|c| {
            c.query_row(
                "SELECT item_version FROM zcode_send_queue WHERE item_id=?1",
                [&b.item_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as u64
        });
        let retract = ItemCommand {
            request_id: "retract-accepted".into(),
            item_id: b.item_id.clone(),
            expected_version: version,
        };
        assert_eq!(
            store.retract(&actor, &retract).err().unwrap().code,
            codes::INVALID_ACTION
        );
        let edit = ItemCommand {
            request_id: "edit-accepted".into(),
            item_id: b.item_id.clone(),
            expected_version: version,
        };
        assert_eq!(
            store.edit(&actor, &edit, now).err().unwrap().code,
            codes::INVALID_ACTION
        );
        // 已受理的 B 仍在途：自动派发不得越过它去发 C。
        svc.flush_one(&key).await.unwrap();
        assert!(fake.sent.lock().unwrap().is_empty());
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["C"]
        );
    }

    /// 插队只发送所选条目；其余条目保持原顺序，派发后队列暂停等待人工继续。
    #[tokio::test]
    async fn d23_jump_sends_only_selected_and_preserves_remaining_order() {
        let fake = d23_fake();
        *fake.busy.lock().unwrap() = true;
        let host = D23TurnHost::new(fake.clone());
        host.set_turn(vec![turn_work("A2-input", "A")], 1);
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        let c = enqueue_text(&svc, &key, "C").await;
        enqueue_text(&svc, &key, "D").await;
        let result = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "jump-c".into(),
                    item_id: c.item_id,
                    expected_version: c.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            result.state,
            super::super::types::QueueOperationState::Completed
        );
        assert_eq!(*host.stops.lock().unwrap(), vec!["A"]);
        assert_eq!(*fake.sent.lock().unwrap(), vec!["C"], "插队只发出所选一条");
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(queued_previews(&view), vec!["B", "D"]);
        let positions: Vec<u32> = view
            .items
            .iter()
            .filter(|item| item.state == QueueItemState::Queued)
            .map(|item| item.position)
            .collect();
        assert_eq!(positions, vec![1, 2], "未选条目保持原顺序");
    }

    /// `activeWorks` 多个候选：不得猜停任意一个；零 stop / 零 send，条目保留。
    #[tokio::test]
    async fn d23_jump_with_multiple_active_works_never_stops() {
        let fake = d23_fake();
        *fake.busy.lock().unwrap() = true;
        let host = D23TurnHost::new(fake.clone());
        host.set_turn(
            vec![turn_work("E1-input", "E1"), turn_work("E2-input", "E2")],
            1,
        );
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        let c = enqueue_text(&svc, &key, "C").await;
        let error = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "jump-ambiguous".into(),
                    item_id: c.item_id,
                    expected_version: c.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("E1".into()),
                    held_queue: None,
                },
            )
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, codes::TARGET_AMBIGUOUS);
        assert!(host.stops.lock().unwrap().is_empty(), "多候选时必须零 stop");
        assert!(fake.sent.lock().unwrap().is_empty(), "多候选时必须零 send");
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
    }

    /// 单个活动工作但不是 primaryTurn：即使执行 id 匹配也不得标记 stop_claimed /
    /// 调用 stop（与手动停止路径同口径），条目保留。
    #[tokio::test]
    async fn d23_jump_never_stops_non_primary_work() {
        let fake = d23_fake();
        *fake.busy.lock().unwrap() = true;
        let host = D23TurnHost::new(fake.clone());
        host.set_turn(
            vec![ActiveWork {
                source_command_id: Some("sub-input".into()),
                kind: "subAgent".into(),
                foreground_execution_id: Some("A".into()),
            }],
            1,
        );
        let db = DeviceStore::memory();
        let store = SqlLocalQueueStore::new(db.clone());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        let c = enqueue_text(&svc, &key, "C").await;
        let error = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "jump-sub-agent".into(),
                    item_id: c.item_id,
                    expected_version: c.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, codes::TARGET_AMBIGUOUS);
        assert!(
            host.stops.lock().unwrap().is_empty(),
            "非 primaryTurn 不得发起 stop"
        );
        assert!(fake.sent.lock().unwrap().is_empty());
        let stop_claimed: i64 = db.with(|c| {
            c.query_row(
                "SELECT stop_claimed FROM zcode_queue_operations WHERE request_id='jump-sub-agent'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(stop_claimed, 0, "非 primaryTurn 不得标记 stop_claimed");
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
    }

    #[tokio::test]
    async fn d23_jump_requires_confirmed_interrupt_capability_before_stop() {
        let fake = d23_fake();
        *fake.busy.lock().unwrap() = true;
        let host = D23TurnHost::new(fake.clone());
        host.set_turn(vec![turn_work("A2-input", "A")], 1);
        host.interrupt_enabled.store(false, Ordering::SeqCst);
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        enqueue_text(&svc, &key, "B").await;
        let c = enqueue_text(&svc, &key, "C").await;
        let error = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "jump-no-interrupt".into(),
                    item_id: c.item_id,
                    expected_version: c.item_version,
                    confirm_stop: true,
                    expected_execution_id: Some("A".into()),
                    held_queue: None,
                },
            )
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, codes::NEEDS_EVIDENCE);
        assert!(host.stops.lock().unwrap().is_empty(), "无终止能力时零 stop");
        assert!(fake.sent.lock().unwrap().is_empty(), "无终止能力时零 send");
        let view = store.view(&actor, &key).unwrap();
        assert!(!view.auto_drain);
        assert_eq!(queued_previews(&view), vec!["B", "C"]);
        let operation = store
            .operation(&actor, "jump-no-interrupt")
            .unwrap()
            .unwrap();
        assert_eq!(
            operation.state,
            super::super::types::QueueOperationState::Failed
        );
        assert_eq!(
            operation.stop_failure,
            Some(StopFailure {
                phase: "before_write".into(),
                code: codes::NEEDS_EVIDENCE.into(),
            })
        );
    }

    /// 空闲插队也要先确认发送能力：send 未开闸时零 claim / 零出站。
    #[tokio::test]
    async fn d23_jump_requires_send_capability_before_claim() {
        let fake = d23_fake();
        let host = D23TurnHost::new(fake.clone());
        host.send_enabled.store(false, Ordering::SeqCst);
        let store = SqlLocalQueueStore::new(DeviceStore::memory());
        let svc = Arc::new(ZcodeQueueService::new(
            store.clone(),
            host.clone(),
            Arc::new(Gate),
        ));
        let actor = QueueActor {
            device_id: "d".into(),
            device_name: "phone".into(),
        };
        let key = TargetKey {
            session_id: "session".into(),
        };
        let b = enqueue_text(&svc, &key, "B").await;
        let error = svc
            .prioritize(
                &actor,
                super::super::types::PriorityCommand {
                    request_id: "jump-no-send".into(),
                    item_id: b.item_id,
                    expected_version: b.item_version,
                    confirm_stop: false,
                    expected_execution_id: None,
                    held_queue: None,
                },
            )
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, codes::NEEDS_EVIDENCE);
        assert_eq!(host.send_attempts.load(Ordering::SeqCst), 0);
        assert_eq!(
            queued_previews(&store.view(&actor, &key).unwrap()),
            vec!["B"]
        );
    }
}
