//! 只读正文观察事件；不序列化临时正文。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CaptureScope {
    pub capture_generation: u64,
    pub owner_epoch: u64,
    pub owner_generation: u64,
    pub host_key: String,
    pub thread_key: String,
}
#[derive(Debug, Clone, Copy)]
pub struct CaptureClock {
    pub mono_ns: u64,
    pub wall_ms: i64,
}
pub enum BodyChange {
    Baseline,
    EmptyItem {
        turn_id: String,
        item_id: String,
        model: Option<String>,
        channel: Option<String>,
    },
    Append {
        turn_id: String,
        item_id: String,
        text: String,
    },
    InvalidatedItem {
        turn_id: String,
        item_id: Option<String>,
    },
    TurnTerminal {
        turn_id: String,
        completed: bool,
    },
}
pub struct BodyFrame {
    pub scope: CaptureScope,
    pub revision: u64,
    pub clock: CaptureClock,
    pub changes: Vec<BodyChange>,
}

/// 远程生命周期唯一权威状态：`Running(g) -> Stopping(g) -> Stopped(g) -> Running(g+1)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteLifecycleState {
    Running(u64),
    Stopping(u64),
    Stopped(u64),
}

impl RemoteLifecycleState {
    pub const fn generation(self) -> u64 {
        match self {
            Self::Running(g) | Self::Stopping(g) | Self::Stopped(g) => g,
        }
    }

    /// 外部单调奇偶代际票据：`Running(g)` 为奇数 `2g - 1`，`Stopping(g)` / `Stopped(g)` 为偶数 `2g`。
    /// 保证进入停机时外部 `remote_generation()` 立即变化，重启后推进到下一个奇数。
    pub const fn capture_token(self) -> u64 {
        match self {
            Self::Running(g) => g.wrapping_mul(2).wrapping_sub(1),
            Self::Stopping(g) | Self::Stopped(g) => g.wrapping_mul(2),
        }
    }
}

/// 单代停机协调结果：保证同代只派生**唯一**一个清理任务，重复停止共享同一个 `done_rx`。
pub(crate) enum BeginStopResult {
    Started {
        gen: u64,
        done_rx: tokio::sync::watch::Receiver<bool>,
    },
    AlreadyStopping {
        gen: u64,
        done_rx: tokio::sync::watch::Receiver<bool>,
    },
    AlreadyStopped(u64),
}

/// 重启请求结果：旧清理仍在飞时排队等待其完成后再原子转 `Running(g+1)`。
pub(crate) enum ResumeDecision {
    ResumedNow(u64),
    WaitCleanup {
        done_rx: tokio::sync::watch::Receiver<bool>,
    },
}

struct LifecycleInner {
    state: RemoteLifecycleState,
    /// 当前代 `Stopping(g)` 唯一清理任务的完成广播（`false -> true`）。
    active_cleanup: Option<(u64, tokio::sync::watch::Sender<bool>)>,
    /// 若重启在 `Stopping(g)` 清理期间到达，登记在此；旧代清理完成后原子转 `Running(g + 1)`。
    pending_restart_from: Option<u64>,
}

/// 远程写入权限与生命周期状态机；关闭/开始停机后已捕获的许可不得在重开时复活，
/// 过期停机票据对新代是完整 no-op；`Stopped(g)` 仅在唯一清理任务实际完成后发布。
pub(crate) struct RemoteWriteGeneration(
    std::sync::Mutex<LifecycleInner>,
    tokio::sync::watch::Sender<u64>,
);

struct GenerationChangeOnDrop<'a>(&'a tokio::sync::watch::Sender<u64>);
impl Drop for GenerationChangeOnDrop<'_> {
    fn drop(&mut self) {
        self.0
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }
}
impl Default for RemoteWriteGeneration {
    fn default() -> Self {
        Self(
            std::sync::Mutex::new(LifecycleInner {
                state: RemoteLifecycleState::Running(1),
                active_cleanup: None,
                pending_restart_from: None,
            }),
            tokio::sync::watch::channel(0).0,
        )
    }
}
impl RemoteWriteGeneration {
    pub fn state(&self) -> RemoteLifecycleState {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).state
    }
    pub fn capture(&self) -> u64 {
        self.state().capture_token()
    }
    pub fn running_capture_token(&self) -> Option<u64> {
        match self.state() {
            state @ RemoteLifecycleState::Running(_) => Some(state.capture_token()),
            RemoteLifecycleState::Stopping(_) | RemoteLifecycleState::Stopped(_) => None,
        }
    }
    pub fn running_generation(&self) -> Option<u64> {
        match self.state() {
            RemoteLifecycleState::Running(g) => Some(g),
            RemoteLifecycleState::Stopping(_) | RemoteLifecycleState::Stopped(_) => None,
        }
    }
    pub fn is_stopping_gen(&self, gen: u64) -> bool {
        self.state() == RemoteLifecycleState::Stopping(gen)
    }
    pub fn is_stopped_gen(&self, gen: u64) -> bool {
        self.state() == RemoteLifecycleState::Stopped(gen)
    }
    /// 协调式开始停机：同代只启动一个清理任务，重复停止共享同一个 `done_rx`。
    pub fn begin_stop_coordinated(&self) -> BeginStopResult {
        let mut notify = false;
        let result = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            match inner.state {
                RemoteLifecycleState::Running(g) => {
                    let (tx, rx) = tokio::sync::watch::channel(false);
                    inner.state = RemoteLifecycleState::Stopping(g);
                    inner.active_cleanup = Some((g, tx));
                    inner.pending_restart_from = None;
                    notify = true;
                    BeginStopResult::Started {
                        gen: g,
                        done_rx: rx,
                    }
                }
                RemoteLifecycleState::Stopping(g) => {
                    // 最新意图为停止：取消尚未生效的排队重启，复用同一清理广播。
                    inner.pending_restart_from = None;
                    let rx = match inner.active_cleanup.as_ref() {
                        Some((cg, tx)) if *cg == g => tx.subscribe(),
                        _ => {
                            let (tx, rx) = tokio::sync::watch::channel(false);
                            inner.active_cleanup = Some((g, tx));
                            return BeginStopResult::Started {
                                gen: g,
                                done_rx: rx,
                            };
                        }
                    };
                    BeginStopResult::AlreadyStopping {
                        gen: g,
                        done_rx: rx,
                    }
                }
                RemoteLifecycleState::Stopped(g) => BeginStopResult::AlreadyStopped(g),
            }
        };
        if notify {
            self.1
                .send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        result
    }
    /// 若当前 `active_cleanup` 恰好属于 `ticket_gen`，返回其完成广播订阅；
    /// 过期票据或已完成时返回 `None`。
    pub fn cleanup_done_rx_for(
        &self,
        ticket_gen: u64,
    ) -> Option<tokio::sync::watch::Receiver<bool>> {
        let inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .active_cleanup
            .as_ref()
            .filter(|(g, _)| *g == ticket_gen)
            .map(|(_, tx)| tx.subscribe())
    }
    /// 返回当前正在进行的停机清理的完成广播订阅（如有）。
    pub fn active_cleanup_rx(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        let inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        inner.active_cleanup.as_ref().map(|(_, tx)| tx.subscribe())
    }
    /// **仅在真实异步资源清理完成后调用**：
    /// - 过期票据（非 `Stopping(ticket_gen)`）为完整 no-op；
    /// - 若清理期间收到重启意图（`pending_restart_from == Some(ticket_gen)`），原子转 `Running(ticket_gen + 1)`；
    /// - 否则原子发布 `Stopped(ticket_gen)`；
    ///
    /// 最后清空 `active_cleanup` 并广播 `done = true` 唤醒所有等待者。
    pub fn publish_cleanup_finished<FStopped, FResumed>(
        &self,
        ticket_gen: u64,
        on_stopped: FStopped,
        on_resumed: FResumed,
    ) -> RemoteLifecycleState
    where
        FStopped: FnOnce(),
        FResumed: FnOnce(u64),
    {
        let _notify = GenerationChangeOnDrop(&self.1);
        let (result, done_tx) = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if inner.state != RemoteLifecycleState::Stopping(ticket_gen) {
                return inner.state;
            }
            let restart = inner.pending_restart_from.take() == Some(ticket_gen);
            let done_tx = inner
                .active_cleanup
                .take()
                .filter(|(g, _)| *g == ticket_gen)
                .map(|(_, tx)| tx);
            if restart {
                let next = ticket_gen.wrapping_add(1);
                inner.state = RemoteLifecycleState::Running(next);
                on_resumed(next);
                (inner.state, done_tx)
            } else {
                inner.state = RemoteLifecycleState::Stopped(ticket_gen);
                on_stopped();
                (inner.state, done_tx)
            }
        };
        if let Some(tx) = done_tx {
            tx.send_replace(true);
        }
        result
    }
    /// 清理任务异常退出（如 panic）时的安全释放：唤醒等待者防永久悬挂，但**不**错误发布 `Stopped(ticket_gen)`。
    pub fn abort_cleanup_without_stopped(&self, ticket_gen: u64) {
        let done_tx = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if inner
                .active_cleanup
                .as_ref()
                .is_some_and(|(g, _)| *g == ticket_gen)
            {
                inner.active_cleanup.take().map(|(_, tx)| tx)
            } else {
                None
            }
        };
        if let Some(tx) = done_tx {
            tx.send_replace(true);
        }
    }
    /// 请求重启：若旧代仍在清理中（`Stopping(g)` + 活动清理），登记排队意图并返回 `WaitCleanup`；
    /// 否则立即原子转 `Running(g + 1)`。
    pub fn request_resume<F: FnOnce(u64)>(&self, on_resumed_now: F) -> ResumeDecision {
        let decision = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            match inner.state {
                RemoteLifecycleState::Stopping(g) => {
                    if let Some(done_rx) = inner
                        .active_cleanup
                        .as_ref()
                        .filter(|(cg, _)| *cg == g)
                        .map(|(_, tx)| tx.subscribe())
                    {
                        inner.pending_restart_from = Some(g);
                        return ResumeDecision::WaitCleanup { done_rx };
                    }
                    let next = g.wrapping_add(1);
                    inner.state = RemoteLifecycleState::Running(next);
                    inner.pending_restart_from = None;
                    on_resumed_now(next);
                    ResumeDecision::ResumedNow(next)
                }
                RemoteLifecycleState::Stopped(g) | RemoteLifecycleState::Running(g) => {
                    let next = g.wrapping_add(1);
                    inner.state = RemoteLifecycleState::Running(next);
                    inner.pending_restart_from = None;
                    on_resumed_now(next);
                    ResumeDecision::ResumedNow(next)
                }
            }
        };
        self.1
            .send_modify(|revision| *revision = revision.wrapping_add(1));
        decision
    }
    /// 原子进入停机中：`Running(g) -> Stopping(g)`，`Stopping(g)` 幂等返回 `Some(g)`，
    /// 已 `Stopped(_)` 返回 `None`。
    pub fn begin_stop(&self) -> Option<u64> {
        match self.begin_stop_coordinated() {
            BeginStopResult::Started { gen, .. } | BeginStopResult::AlreadyStopping { gen, .. } => {
                Some(gen)
            }
            BeginStopResult::AlreadyStopped(_) => None,
        }
    }
    /// 仅当当前仍为 `Stopping(ticket_gen)` 时原子转入 `Stopped(ticket_gen)` 并在同一把锁内执行 `on_stopped`；
    /// 任何其他状态（含重启后的 `Running(g2)`、新代 `Stopping(g2)`、已 `Stopped(_)`）均为完整 no-op。
    pub fn complete_stop_and<F: FnOnce()>(&self, ticket_gen: u64, on_stopped: F) -> bool {
        let _notify = GenerationChangeOnDrop(&self.1);
        let (done, done_tx) = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if inner.state != RemoteLifecycleState::Stopping(ticket_gen) {
                return false;
            }
            inner.state = RemoteLifecycleState::Stopped(ticket_gen);
            inner.pending_restart_from = None;
            let done_tx = inner
                .active_cleanup
                .take()
                .filter(|(g, _)| *g == ticket_gen)
                .map(|(_, tx)| tx);
            on_stopped();
            (true, done_tx)
        };
        if let Some(tx) = done_tx {
            tx.send_replace(true);
        }
        done
    }
    /// 直接停机（无票据；将 `Running(g) | Stopping(g)` 推进到 `Stopped(g)`）。
    pub fn stop(&self) {
        let _notify = GenerationChangeOnDrop(&self.1);
        let done_tx = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let g = inner.state.generation();
            let done_tx = inner.active_cleanup.take().map(|(_, tx)| tx);
            inner.pending_restart_from = None;
            if !matches!(inner.state, RemoteLifecycleState::Stopped(_)) {
                inner.state = RemoteLifecycleState::Stopped(g);
            }
            done_tx
        };
        if let Some(tx) = done_tx {
            tx.send_replace(true);
        }
    }
    /// 推进到新的运行代际 `Running(g + 1)` 并在同一把锁内执行 `on_resumed`。
    pub fn resume_next_and<F: FnOnce(u64)>(&self, on_resumed: F) -> u64 {
        let _notify = GenerationChangeOnDrop(&self.1);
        let (next, done_tx) = {
            let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let next = inner.state.generation().wrapping_add(1);
            let done_tx = inner.active_cleanup.take().map(|(_, tx)| tx);
            inner.pending_restart_from = None;
            inner.state = RemoteLifecycleState::Running(next);
            on_resumed(next);
            (next, done_tx)
        };
        if let Some(tx) = done_tx {
            tx.send_replace(true);
        }
        next
    }
    #[cfg(test)]
    pub fn resume(&self) {
        let _ = self.resume_next_and(|_| {});
    }
    pub fn valid(&self, generation: u64) -> bool {
        matches!(
            self.state(),
            state @ RemoteLifecycleState::Running(_) if state.capture_token() == generation
        )
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.1.subscribe()
    }

    /// 与停用/重开共用一次非阻塞首写的短许可；回调不得等待或异步挂起。
    pub(crate) fn with_first_write<R>(&self, generation: u64, f: impl FnOnce() -> R) -> Option<R> {
        let inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        matches!(
            inner.state,
            state @ RemoteLifecycleState::Running(_) if state.capture_token() == generation
        )
        .then(f)
    }
}

#[cfg(test)]
mod tests {
    use super::{BeginStopResult, RemoteLifecycleState, RemoteWriteGeneration, ResumeDecision};
    #[test]
    fn stop_reopen_rejects_stale_write_generation() {
        let gate = RemoteWriteGeneration::default();
        let old = gate.capture();
        assert_eq!(old, 1);
        assert_eq!(gate.state(), RemoteLifecycleState::Running(1));
        assert!(gate.valid(old));
        gate.stop();
        assert_eq!(gate.state(), RemoteLifecycleState::Stopped(1));
        assert_eq!(gate.capture(), 2);
        assert_ne!(gate.capture(), old);
        assert!(!gate.valid(old));
        gate.resume();
        assert!(!gate.valid(old));
        assert_eq!(gate.state(), RemoteLifecycleState::Running(2));
        assert_eq!(gate.capture(), 3);
        assert!(gate.valid(gate.capture()));
    }

    #[test]
    fn stale_stop_ticket_is_complete_noop_after_restart() {
        let gate = RemoteWriteGeneration::default();
        let old_token = gate.capture();
        let g1 = gate.begin_stop().expect("begin stop g1");
        assert_eq!(gate.state(), RemoteLifecycleState::Stopping(g1));
        assert_eq!(gate.running_generation(), None);
        assert_eq!(gate.running_capture_token(), None);
        assert_ne!(gate.capture(), old_token);
        assert!(!gate.valid(old_token));
        assert_eq!(gate.begin_stop(), Some(g1), "idempotent while stopping");

        let mut resumed_flag = false;
        let g2 = gate.resume_next_and(|_| resumed_flag = true);
        assert!(resumed_flag);
        assert_eq!(g2, g1 + 1);
        assert_eq!(gate.state(), RemoteLifecycleState::Running(g2));

        let mut stale_ran = false;
        assert!(!gate.complete_stop_and(g1, || stale_ran = true));
        assert!(!stale_ran);
        assert_eq!(gate.state(), RemoteLifecycleState::Running(g2));
        assert!(!gate.valid(old_token));
        assert!(gate.valid(gate.capture()));
    }

    #[test]
    fn duplicate_stop_shares_single_cleanup_and_defers_stopped_until_finished() {
        let gate = RemoteWriteGeneration::default();
        let (g1, rx1) = match gate.begin_stop_coordinated() {
            BeginStopResult::Started { gen, done_rx } => (gen, done_rx),
            _ => panic!("expected Started"),
        };
        let (g1_dup, rx2) = match gate.begin_stop_coordinated() {
            BeginStopResult::AlreadyStopping { gen, done_rx } => (gen, done_rx),
            _ => panic!("expected AlreadyStopping"),
        };
        assert_eq!(g1, g1_dup);
        assert_eq!(gate.state(), RemoteLifecycleState::Stopping(g1));
        assert!(!*rx1.borrow());
        assert!(!*rx2.borrow());

        let mut stopped = false;
        let final_state =
            gate.publish_cleanup_finished(g1, || stopped = true, |_| panic!("unexpected resume"));
        assert!(stopped);
        assert_eq!(final_state, RemoteLifecycleState::Stopped(g1));
        assert!(*rx1.borrow());
        assert!(*rx2.borrow());
    }

    #[test]
    fn resume_during_cleanup_waits_and_transitions_atomically() {
        let gate = RemoteWriteGeneration::default();
        let (g1, _rx1) = match gate.begin_stop_coordinated() {
            BeginStopResult::Started { gen, done_rx } => (gen, done_rx),
            _ => panic!("expected Started"),
        };
        let resume_rx = match gate.request_resume(|_| panic!("must wait for cleanup")) {
            ResumeDecision::WaitCleanup { done_rx } => done_rx,
            ResumeDecision::ResumedNow(_) => panic!("must not resume before cleanup finishes"),
        };
        assert_eq!(gate.state(), RemoteLifecycleState::Stopping(g1));
        assert!(!*resume_rx.borrow());

        let mut resumed_gen = None;
        let final_state = gate.publish_cleanup_finished(
            g1,
            || panic!("must transition to Running, not Stopped"),
            |next| resumed_gen = Some(next),
        );
        assert_eq!(resumed_gen, Some(g1 + 1));
        assert_eq!(final_state, RemoteLifecycleState::Running(g1 + 1));
        assert!(*resume_rx.borrow());

        let stale_state = gate.publish_cleanup_finished(
            g1,
            || panic!("stale ticket must not stop new gen"),
            |_| panic!("stale ticket must not resume new gen"),
        );
        assert_eq!(stale_state, RemoteLifecycleState::Running(g1 + 1));
    }
}

/// 限量观察事件，队列丢帧显式通知消费者撤销未结算候选。
pub enum BodyEvent {
    Frame(BodyFrame),
    Lost,
}
const QUEUED_BODY_LIMIT: usize = 16 * 1024 * 1024;
const QUEUED_ITEM_LIMIT: usize = 1024 * 1024;
/// 事件、候选和后台分词任务共用的字节账本。
#[derive(Default)]
pub struct SharedBodyBudget {
    occupied: std::sync::atomic::AtomicUsize,
    rejected: std::sync::atomic::AtomicU64,
}
impl SharedBodyBudget {
    pub fn rejections(&self) -> u64 {
        self.rejected.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn used_bytes(&self) -> usize {
        self.occupied.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub(crate) fn record_rejection(&self) {
        self.rejected
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    pub(crate) fn reserve(&self, bytes: usize) -> bool {
        use std::sync::atomic::Ordering;
        // 同 connection.rs Budget：CAS 循环替代已弃用的 fetch_update。
        let mut used = self.occupied.load(Ordering::SeqCst);
        let ok = loop {
            let Some(next) = used
                .checked_add(bytes)
                .filter(|next| *next <= QUEUED_BODY_LIMIT)
            else {
                break false;
            };
            match self
                .occupied
                .compare_exchange(used, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => break true,
                Err(actual) => used = actual,
            }
        };
        if !ok {
            self.record_rejection();
        }
        ok
    }
    pub(crate) fn release(&self, bytes: usize) {
        self.occupied
            .fetch_sub(bytes, std::sync::atomic::Ordering::SeqCst);
    }
}
pub(crate) struct BodyReservation {
    budget: std::sync::Arc<SharedBodyBudget>,
    bytes: usize,
}
impl BodyReservation {
    pub(crate) fn new(budget: std::sync::Arc<SharedBodyBudget>) -> Self {
        Self { budget, bytes: 0 }
    }
    pub(crate) fn grow(&mut self, bytes: usize) -> bool {
        if self.budget.reserve(bytes) {
            self.bytes += bytes;
            true
        } else {
            false
        }
    }
}
impl Drop for BodyReservation {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}
struct QueuedBodyFrame {
    frame: Option<BodyFrame>,
    _reservation: BodyReservation,
}
impl QueuedBodyFrame {
    fn take_frame(&mut self) -> BodyFrame {
        self.frame.take().expect("frame present")
    }
}
struct ProducerState {
    active: usize,
    open: bool,
    signal: tokio::sync::watch::Sender<u64>,
    sequence: u64,
}
struct ProducerControl(std::sync::Mutex<ProducerState>);
pub(crate) struct BodyProducerGuard(std::sync::Arc<ProducerControl>);
impl Drop for BodyProducerGuard {
    fn drop(&mut self) {
        let mut state = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
        state.active = state.active.saturating_sub(1);
        state.sequence = state.sequence.wrapping_add(1);
        state.signal.send_replace(state.sequence);
    }
}
struct BodyEventPublisher {
    tx: tokio::sync::mpsc::Sender<(u64, QueuedBodyFrame)>,
    loss: tokio::sync::watch::Sender<u64>,
    epoch: u64,
    budget: std::sync::Arc<SharedBodyBudget>,
    producers: std::sync::Arc<ProducerControl>,
}
#[derive(Clone)]
pub struct BodyEventSender(std::sync::Arc<std::sync::Mutex<BodyEventPublisher>>);
pub struct BodyEventReceiver {
    rx: tokio::sync::mpsc::Receiver<(u64, QueuedBodyFrame)>,
    loss: tokio::sync::watch::Receiver<u64>,
    seen: u64,
    pending: Option<(u64, QueuedBodyFrame)>,
    delivered: Option<QueuedBodyFrame>,
    budget: std::sync::Arc<SharedBodyBudget>,
    producers: std::sync::Arc<ProducerControl>,
}
pub fn body_event_channel(capacity: usize) -> (BodyEventSender, BodyEventReceiver) {
    let (tx, rx) = tokio::sync::mpsc::channel(capacity);
    let (loss, loss_rx) = tokio::sync::watch::channel(0);
    let budget = std::sync::Arc::new(SharedBodyBudget::default());
    let producers = std::sync::Arc::new(ProducerControl(std::sync::Mutex::new(ProducerState {
        active: 0,
        open: true,
        signal: tokio::sync::watch::channel(0).0,
        sequence: 0,
    })));
    (
        BodyEventSender(std::sync::Arc::new(std::sync::Mutex::new(
            BodyEventPublisher {
                tx,
                loss,
                epoch: 0,
                budget: budget.clone(),
                producers: producers.clone(),
            },
        ))),
        BodyEventReceiver {
            rx,
            loss: loss_rx,
            seen: 0,
            pending: None,
            delivered: None,
            budget,
            producers,
        },
    )
}
impl BodyEventPublisher {
    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.loss.send_replace(self.epoch);
    }
}
impl BodyEventSender {
    pub(crate) fn reject_budget(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.budget.record_rejection();
        state.invalidate();
    }
    pub(crate) fn try_reserve_temporary(&self, bytes: usize) -> Option<BodyReservation> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state
            .producers
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .open
        {
            return None;
        }
        let mut reservation = BodyReservation::new(state.budget.clone());
        if reservation.grow(bytes) {
            Some(reservation)
        } else {
            state.invalidate();
            None
        }
    }
    pub(crate) fn begin_producer(&self) -> Option<BodyProducerGuard> {
        let publisher = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let control = publisher.producers.clone();
        let mut state = control.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state.open {
            return None;
        }
        state.active = state.active.checked_add(1)?;
        drop(state);
        Some(BodyProducerGuard(control))
    }
    pub(crate) fn close(&self) {
        let publisher = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = publisher
            .producers
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.open = false;
    }
    pub fn invalidate(&self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .invalidate();
    }
    pub fn try_send(&self, frame: BodyFrame) -> bool {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state
            .producers
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .open
        {
            return false;
        }
        let mut bytes = 0usize;
        for change in &frame.changes {
            if let BodyChange::Append { text, .. } = change {
                if text.len() > QUEUED_ITEM_LIMIT {
                    state.budget.record_rejection();
                    state.invalidate();
                    return false;
                }
                bytes = bytes.saturating_add(text.len());
            }
        }
        let mut reservation = BodyReservation::new(state.budget.clone());
        if !reservation.grow(bytes) {
            state.invalidate();
            return false;
        }
        let queued = QueuedBodyFrame {
            frame: Some(frame),
            _reservation: reservation,
        };
        match state.tx.try_send((state.epoch, queued)) {
            Ok(()) => true,
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                state.invalidate();
                false
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
        }
    }
}
impl BodyEventReceiver {
    /// 禁止新的采集生产者并等待已有正文副本释放。
    pub async fn close_and_wait(&mut self) {
        let mut signal = {
            let mut state = self.producers.0.lock().unwrap_or_else(|e| e.into_inner());
            state.open = false;
            state.signal.subscribe()
        };
        loop {
            if self
                .producers
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active
                == 0
            {
                break;
            }
            if signal.changed().await.is_err() {
                break;
            }
        }
    }
    pub fn memory_budget(&self) -> std::sync::Arc<SharedBodyBudget> {
        self.budget.clone()
    }
    /// 已交付帧处理完成后释放其缓冲预留。
    pub fn release_delivered(&mut self) {
        self.delivered = None;
    }
    pub async fn recv(&mut self) -> Option<BodyEvent> {
        self.release_delivered();
        loop {
            let epoch = *self.loss.borrow_and_update();
            if epoch != self.seen {
                self.seen = epoch;
                if self.pending.as_ref().is_some_and(|(v, _)| *v != epoch) {
                    self.pending = None;
                }
                while self.pending.is_none() {
                    match self.rx.try_recv() {
                        Ok((item_epoch, frame)) if item_epoch == epoch => {
                            self.pending = Some((item_epoch, frame));
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                return Some(BodyEvent::Lost);
            }
            let item = if let Some(item) = self.pending.take() {
                Some(item)
            } else {
                tokio::select! { biased;
                    changed=self.loss.changed()=>{if changed.is_err(){return None;} continue;},
                    item=self.rx.recv()=>item,
                }
            };
            let (item_epoch, mut frame) = item?;
            let current = *self.loss.borrow();
            if current != self.seen {
                if item_epoch == current {
                    self.pending = Some((item_epoch, frame));
                }
                continue;
            }
            if item_epoch == self.seen {
                let body = frame.take_frame();
                self.delivered = Some(frame);
                return Some(BodyEvent::Frame(body));
            }
        }
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    fn frame(revision: u64) -> BodyFrame {
        BodyFrame {
            scope: CaptureScope {
                capture_generation: 1,
                owner_epoch: 1,
                owner_generation: 1,
                host_key: "h".into(),
                thread_key: "t".into(),
            },
            revision,
            clock: CaptureClock {
                mono_ns: revision,
                wall_ms: revision as i64,
            },
            changes: vec![],
        }
    }
    #[tokio::test]
    async fn overflow_invalidates_before_any_old_frame_is_delivered() {
        let (tx, mut rx) = body_event_channel(1);
        assert!(tx.try_send(frame(1)));
        assert!(!tx.try_send(frame(2)));
        assert!(matches!(rx.recv().await, Some(BodyEvent::Lost)));
        assert!(tx.try_send(frame(3)));
        assert!(matches!(rx.recv().await,Some(BodyEvent::Frame(f)) if f.revision==3));
    }
    #[tokio::test]
    async fn loss_wakes_waiting_receiver_without_followup_frame() {
        let (tx, mut rx) = body_event_channel(1);
        let waiting = tokio::spawn(async move { rx.recv().await });
        tokio::task::yield_now().await;
        tx.invalidate();
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
            .await
            .expect("loss must wake receiver")
            .unwrap();
        assert!(matches!(event, Some(BodyEvent::Lost)));
    }
    #[tokio::test]
    async fn oversize_body_event_is_dropped_and_invalidates() {
        let (tx, mut rx) = body_event_channel(2);
        let mut big = frame(1);
        big.changes.push(BodyChange::Append {
            turn_id: "t".into(),
            item_id: "i".into(),
            text: "a".repeat(1024 * 1024 + 1),
        });
        let budget = rx.memory_budget();
        assert!(!tx.try_send(big));
        assert_eq!(
            budget.rejections(),
            1,
            "budget exclusion must be diagnosable"
        );
        assert!(matches!(rx.recv().await, Some(BodyEvent::Lost)));
    }
    #[tokio::test]
    async fn queued_body_budget_is_global_and_reclaimed_on_loss() {
        let (tx, mut rx) = body_event_channel(32);
        for n in 0..16 {
            let mut f = frame(n + 1);
            f.changes.push(BodyChange::Append {
                turn_id: "t".into(),
                item_id: format!("{n}"),
                text: "a".repeat(1024 * 1024),
            });
            assert!(tx.try_send(f));
        }
        let mut excess = frame(17);
        excess.changes.push(BodyChange::Append {
            turn_id: "t".into(),
            item_id: "overflow".into(),
            text: "x".into(),
        });
        assert!(!tx.try_send(excess));
        assert!(matches!(rx.recv().await, Some(BodyEvent::Lost)));
        let mut next = frame(18);
        next.changes.push(BodyChange::Append {
            turn_id: "t".into(),
            item_id: "next".into(),
            text: "a".repeat(1024 * 1024),
        });
        assert!(tx.try_send(next));
        assert!(matches!(rx.recv().await,Some(BodyEvent::Frame(f)) if f.revision==18));
    }
    #[tokio::test]
    async fn patch_temporary_copies_share_global_budget() {
        let (tx, mut rx) = body_event_channel(2);
        let budget = rx.memory_budget();
        let mut candidates = BodyReservation::new(budget);
        assert!(candidates.grow(15 * 1024 * 1024));
        assert!(tx.try_reserve_temporary(2 * 1024 * 1024).is_none());
        assert!(matches!(rx.recv().await, Some(BodyEvent::Lost)));
    }
}

// 只在历史结构变化时重建 canonical 引用，正文补丁只访问被修改的 item。
#[derive(Default)]
pub(crate) struct BodyPatchTracker {
    references: std::collections::HashSet<String>,
    active: std::collections::HashMap<String, String>,
    complete: bool,
}
struct ItemBefore {
    id: String,
    text: String,
}
struct ItemTouch {
    entity: String,
    index: usize,
    operation: String,
    before: Option<ItemBefore>,
    last_proposed: Option<String>,
    invalid: bool,
    structural: bool,
}
pub(crate) struct PreparedBodyPatch {
    items: Vec<ItemTouch>,
    turns: std::collections::HashSet<String>,
    added: std::collections::HashSet<String>,
    invalid: std::collections::HashSet<String>,
    structural: bool,
    reset: bool,
}
fn body_entities(state: &serde_json::Value) -> Option<&serde_json::Map<String, serde_json::Value>> {
    state
        .pointer("/turnHistory/history/entitiesByKey")?
        .as_object()
}
/// 识别指向 `items[<index>]` 的补丁路径；非该形状返回 None。
fn item_patch_path(path: &[serde_json::Value]) -> Option<(&str, usize)> {
    if path.first().and_then(|v| v.as_str()) != Some("turnHistory")
        || path.get(1).and_then(|v| v.as_str()) != Some("history")
        || path.get(2).and_then(|v| v.as_str()) != Some("entitiesByKey")
        || path.get(4).and_then(|v| v.as_str()) != Some("items")
    {
        return None;
    }
    let entity = path.get(3).and_then(|v| v.as_str())?;
    let index = path
        .get(5)
        .and_then(|v| v.as_u64())
        .and_then(|v| usize::try_from(v).ok())?;
    Some((entity, index))
}
fn body_item(state: &serde_json::Value, entity: &str, index: usize) -> Option<ItemBefore> {
    let item = body_entities(state)?
        .get(entity)?
        .get("items")?
        .as_array()?
        .get(index)?;
    if item.get("type")?.as_str()? != "agentMessage" {
        return None;
    }
    let text = item.get("text")?.as_str()?;
    if text.len() > 1024 * 1024 {
        return None;
    }
    Some(ItemBefore {
        id: item.get("id")?.as_str()?.to_owned(),
        text: text.to_owned(),
    })
}
impl BodyPatchTracker {
    fn refresh_references(&mut self, state: &serde_json::Value) {
        self.references.clear();
        if let Some(islands) = state
            .pointer("/turnHistory/history/islands")
            .and_then(|v| v.as_array())
        {
            for island in islands {
                if let Some(entries) = island.get("entries").and_then(|v| v.as_array()) {
                    for entry in entries {
                        if let Some(value) = entry.get("value").and_then(|v| v.as_str()) {
                            self.references.insert(value.to_owned());
                        }
                    }
                }
            }
        }
        self.complete = state
            .pointer("/turnHistory/history/isComplete")
            .and_then(|v| v.as_bool())
            == Some(true);
    }
    pub(crate) fn baseline(&mut self, state: &serde_json::Value) {
        self.active.clear();
        self.refresh_references(state);
        if !self.complete {
            return;
        }
        let Some(entities) = body_entities(state) else {
            return;
        };
        let mut counts = std::collections::HashMap::<&str, usize>::new();
        for key in &self.references {
            if let Some(id) = entities
                .get(key)
                .and_then(|turn| turn.get("turnId"))
                .and_then(|id| id.as_str())
            {
                *counts.entry(id).or_default() += 1;
            }
        }
        for key in &self.references {
            let Some(turn) = entities.get(key) else {
                continue;
            };
            let Some(id) = turn
                .get("turnId")
                .and_then(|value| value.as_str())
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            if turn.get("status").and_then(|value| value.as_str()) != Some("inProgress")
                || counts.get(id) != Some(&1)
            {
                continue;
            }
            let Some(items) = turn.get("items").and_then(|value| value.as_array()) else {
                continue;
            };
            let mut ids = std::collections::HashSet::new();
            if items.iter().any(
                |item| match item.get("id").and_then(|value| value.as_str()) {
                    Some(item_id) if !item_id.is_empty() => !ids.insert(item_id),
                    _ => item.get("type").and_then(|value| value.as_str()) == Some("agentMessage"),
                },
            ) {
                continue;
            }
            self.active.insert(key.clone(), id.to_owned());
        }
    }
    pub(crate) fn exceeds_item_limit(
        &self,
        state: &serde_json::Value,
        change: &serde_json::Value,
    ) -> bool {
        let Some(ops) = change.get("patches").and_then(|v| v.as_array()) else {
            return false;
        };
        ops.iter().any(|op| {
            let Some(path) = op.get("path").and_then(|v| v.as_array()) else {
                return false;
            };
            let Some((entity, index)) = item_patch_path(path) else {
                return false;
            };
            if !self.active.contains_key(entity) {
                return false;
            }
            let value = op.get("value");
            if path.len() == 6 {
                return value.is_some_and(|v| {
                    v.get("type").and_then(|t| t.as_str()) == Some("agentMessage")
                        && v.get("text")
                            .and_then(|t| t.as_str())
                            .is_some_and(|text| text.len() > QUEUED_ITEM_LIMIT)
                });
            }
            if path.len() != 7 || path[6].as_str() != Some("text") {
                return false;
            }
            let agent = body_entities(state)
                .and_then(|e| e.get(entity))
                .and_then(|t| t.get("items"))
                .and_then(|v| v.as_array())
                .and_then(|items| items.get(index))
                .is_some_and(|item| {
                    item.get("type").and_then(|t| t.as_str()) == Some("agentMessage")
                });
            agent
                && value
                    .and_then(|v| v.as_str())
                    .is_some_and(|text| text.len() > QUEUED_ITEM_LIMIT)
        })
    }
    /// 复制受影响正文前的保守预算；不复制正文，也不遍历整个历史。
    pub(crate) fn temporary_bytes(
        &self,
        state: &serde_json::Value,
        change: &serde_json::Value,
    ) -> usize {
        let Some(ops) = change.get("patches").and_then(|value| value.as_array()) else {
            return 0;
        };
        // 同一 item 的多次修改只保留一份旧值和一份最新值；不得按操作数重复预留。
        let mut items = std::collections::HashMap::<(&str, usize), (usize, usize, bool)>::new();
        let mut structural = std::collections::HashMap::<&str, usize>::new();
        for op in ops {
            let Some(path) = op.get("path").and_then(|value| value.as_array()) else {
                continue;
            };
            let Some((entity, index)) = item_patch_path(path) else {
                continue;
            };
            if !self.active.contains_key(entity) {
                continue;
            }
            let old_item = body_entities(state)
                .and_then(|entities| entities.get(entity))
                .and_then(|turn| turn.get("items"))
                .and_then(|items| items.as_array())
                .and_then(|items| items.get(index));
            let old_agent = old_item.is_some_and(|item| {
                item.get("type").and_then(|kind| kind.as_str()) == Some("agentMessage")
            });
            if path.len() == 7 && !old_agent {
                continue;
            }
            let op_name = op.get("op").and_then(|v| v.as_str()).unwrap_or("");
            let old = if old_agent && !(path.len() == 6 && op_name == "add") {
                old_item
                    .and_then(|item| item.get("text"))
                    .and_then(|text| text.as_str())
                    .map_or(0, str::len)
                    .min(QUEUED_ITEM_LIMIT)
            } else {
                0
            };
            let value = op.get("value");
            let new = if path.len() == 7 {
                value.and_then(|v| v.as_str()).map_or(0, str::len)
            } else {
                value
                    .filter(|v| {
                        v.get("type").and_then(|kind| kind.as_str()) == Some("agentMessage")
                    })
                    .and_then(|v| v.get("text"))
                    .and_then(|v| v.as_str())
                    .map_or(0, str::len)
            }
            .min(QUEUED_ITEM_LIMIT);
            let is_structural = path.len() == 6;
            if is_structural {
                *structural.entry(entity).or_default() += 1;
            }
            let entry = items.entry((entity, index)).or_insert((old, 0, false));
            entry.0 = entry.0.max(old);
            entry.1 = entry.1.max(new);
            entry.2 |= is_structural;
        }
        items
            .into_iter()
            .fold(0usize, |total, ((entity, _), (old, new, is_structural))| {
                let new = if is_structural && structural.get(entity).copied().unwrap_or(0) > 1 {
                    new.max(QUEUED_ITEM_LIMIT)
                } else {
                    new
                };
                total.saturating_add(
                    old.saturating_add(new.saturating_mul(2))
                        .saturating_add(new.saturating_sub(old)),
                )
            })
    }
    pub(crate) fn prepare(
        &self,
        state: &serde_json::Value,
        change: &serde_json::Value,
    ) -> PreparedBodyPatch {
        let mut p = PreparedBodyPatch {
            items: Vec::new(),
            turns: Default::default(),
            added: Default::default(),
            invalid: Default::default(),
            structural: false,
            reset: false,
        };
        let Some(ops) = change.get("patches").and_then(|v| v.as_array()) else {
            p.reset = true;
            return p;
        };
        for op in ops {
            let Some(path) = op.get("path").and_then(|v| v.as_array()) else {
                p.reset = true;
                continue;
            };
            if path.first().and_then(|v| v.as_str()) != Some("turnHistory") {
                continue;
            }
            if path.get(1).and_then(|v| v.as_str()) != Some("history") {
                p.reset = true;
                continue;
            }
            match path.get(2).and_then(|v| v.as_str()) {
                Some("islands") => {
                    p.structural = true;
                }
                Some("isComplete") => {
                    p.reset = true;
                }
                Some("entitiesByKey") => {
                    let Some(entity) = path.get(3).and_then(|v| v.as_str()) else {
                        p.reset = true;
                        continue;
                    };
                    let name = op.get("op").and_then(|v| v.as_str()).unwrap_or("");
                    if path.len() == 4 {
                        if name == "add"
                            && body_entities(state).and_then(|e| e.get(entity)).is_none()
                        {
                            p.added.insert(entity.to_owned());
                        } else {
                            p.invalid.insert(entity.to_owned());
                        }
                        continue;
                    }
                    match path.get(4).and_then(|v| v.as_str()) {
                        Some("status") => {
                            p.turns.insert(entity.to_owned());
                        }
                        Some("items") => {
                            if !self.active.contains_key(entity) {
                                continue;
                            }
                            let item_type = op
                                .get("value")
                                .and_then(|v| v.get("type"))
                                .and_then(|v| v.as_str());
                            if matches!(item_type, Some("error" | "retry")) {
                                p.invalid.insert(entity.to_owned());
                                continue;
                            }
                            let Some(index) = path
                                .get(5)
                                .and_then(|v| v.as_u64())
                                .and_then(|v| usize::try_from(v).ok())
                            else {
                                p.invalid.insert(entity.to_owned());
                                continue;
                            };
                            // 思考摘要和工具状态不是正文。先按旧 item 类型区分，
                            // 不能因其嵌套增量路径就撤销整个回合的正文观察。
                            // id/type 改动仍交给下面的身份保护处理。
                            if path.len() > 6 && !matches!(path[6].as_str(), Some("id" | "type")) {
                                let kind = body_entities(state)
                                    .and_then(|entities| entities.get(entity))
                                    .and_then(|turn| turn.get("items"))
                                    .and_then(|items| items.as_array())
                                    .and_then(|items| items.get(index))
                                    .and_then(|item| item.get("type"))
                                    .and_then(|kind| kind.as_str());
                                if matches!(kind, Some("error" | "retry")) {
                                    p.invalid.insert(entity.to_owned());
                                    continue;
                                }
                                if kind.is_some_and(|kind| kind != "agentMessage") {
                                    continue;
                                }
                            }
                            if path.len() > 7
                                || (path.len() == 7 && path[6].as_str() != Some("text"))
                            {
                                if path.len() == 7
                                    && matches!(
                                        path[6].as_str(),
                                        Some(
                                            "startedAtMs"
                                                | "completedAtMs"
                                                | "phase"
                                                | "memoryCitation"
                                                | "delivery"
                                                | "questions"
                                        )
                                    )
                                {
                                    continue;
                                }
                                p.invalid.insert(entity.to_owned());
                                continue;
                            }
                            if path.len() == 7 {
                                let old_item = body_entities(state)
                                    .and_then(|entities| entities.get(entity))
                                    .and_then(|turn| turn.get("items"))
                                    .and_then(|items| items.as_array())
                                    .and_then(|items| items.get(index));
                                if !old_item.is_some_and(|item| {
                                    item.get("type").and_then(|kind| kind.as_str())
                                        == Some("agentMessage")
                                }) {
                                    continue;
                                }
                            }
                            let proposed = if path.len() == 7 && name == "replace" {
                                op.get("value")
                                    .and_then(|v| v.as_str())
                                    .filter(|text| text.len() <= 1024 * 1024)
                            } else {
                                None
                            };
                            if let Some(existing) = p
                                .items
                                .iter_mut()
                                .find(|item| item.entity == entity && item.index == index)
                            {
                                let prior = existing.last_proposed.as_deref();
                                match (prior, proposed) {
                                    (Some(old), Some(next)) if next.starts_with(old) => {
                                        existing.last_proposed = Some(next.to_owned())
                                    }
                                    _ => existing.invalid = true,
                                }
                            } else {
                                let before = if path.len() == 6 && name == "add" {
                                    None
                                } else {
                                    body_item(state, entity, index)
                                };
                                let invalid = match (&before, proposed) {
                                    (Some(old), Some(next)) => !next.starts_with(&old.text),
                                    _ => false,
                                };
                                p.items.push(ItemTouch {
                                    entity: entity.to_owned(),
                                    index,
                                    operation: name.to_owned(),
                                    before,
                                    last_proposed: proposed.map(str::to_owned),
                                    invalid,
                                    structural: path.len() == 6,
                                });
                            }
                        }
                        // 实机观察到的完成标记、工具计时和 hook 元数据不改变正文。
                        // 回合身份、状态和 items 仍由各自分支严格检查。
                        Some(
                            "params"
                            | "completedItemIds"
                            | "commandExecutionStartedAtMsById"
                            | "hookRuns"
                            | "durationMs"
                            | "turnStartedAtMs"
                            | "finalAssistantStartedAtMs"
                            | "firstTurnWorkItemStartedAtMs"
                            | "aeonAssistantMessageStartedAtMsById"
                            | "agentMessageCompletedAtMsById"
                            | "diff"
                            | "localMetadata"
                            | "requestedReasoningEffort"
                            | "mcpAppModelContextAttachments"
                            | "automationKind"
                            | "automationNotificationDecision",
                        ) => {}
                        Some(_) | None => {
                            p.invalid.insert(entity.to_owned());
                        }
                    }
                }
                Some(_) => {}
                None => {
                    p.reset = true;
                }
            }
        }
        p
    }
    pub(crate) fn finish(
        &mut self,
        state: &serde_json::Value,
        p: PreparedBodyPatch,
    ) -> Vec<BodyChange> {
        if p.reset {
            self.baseline(state);
            return vec![BodyChange::Baseline];
        }
        if p.structural {
            self.refresh_references(state);
        }
        if !self.complete {
            self.baseline(state);
            return vec![BodyChange::Baseline];
        }
        let Some(entities) = body_entities(state) else {
            self.baseline(state);
            return vec![BodyChange::Baseline];
        };
        let mut changes = Vec::new();
        let mut identities = std::collections::HashMap::<&str, usize>::new();
        if p.structural || !p.added.is_empty() {
            for key in &self.references {
                if let Some(id) = entities
                    .get(key)
                    .and_then(|turn| turn.get("turnId"))
                    .and_then(|id| id.as_str())
                {
                    *identities.entry(id).or_default() += 1;
                }
            }
        }
        if p.structural || !p.added.is_empty() {
            let removed: Vec<_> = self
                .active
                .iter()
                .filter(|(key, id)| {
                    !self.references.contains(*key)
                        || identities.get(id.as_str()).copied() != Some(1)
                })
                .map(|(key, _)| key.clone())
                .collect();
            for entity in removed {
                if let Some(turn_id) = self.active.remove(&entity) {
                    changes.push(BodyChange::InvalidatedItem {
                        turn_id,
                        item_id: None,
                    });
                }
            }
        }
        for entity in p.invalid {
            if let Some(turn_id) = self.active.remove(&entity) {
                changes.push(BodyChange::InvalidatedItem {
                    turn_id,
                    item_id: None,
                });
            }
        }
        for entity in p.added {
            let Some(turn) = entities.get(&entity) else {
                continue;
            };
            if !self.references.contains(&entity)
                || turn.get("status").and_then(|v| v.as_str()) != Some("inProgress")
            {
                continue;
            }
            let Some(id) = turn.get("turnId").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(items) = turn.get("items").and_then(|v| v.as_array()) else {
                continue;
            };
            let mut item_ids = std::collections::HashSet::new();
            let ambiguous =
                items
                    .iter()
                    .any(|item| match item.get("id").and_then(|v| v.as_str()) {
                        Some(item_id) if !item_id.is_empty() => !item_ids.insert(item_id),
                        _ => item.get("type").and_then(|v| v.as_str()) == Some("agentMessage"),
                    });
            if ambiguous
                || items
                    .iter()
                    .any(|item| item.get("type").and_then(|v| v.as_str()) == Some("error"))
                || identities.get(id).copied() != Some(1)
                || self.active.values().any(|value| value == id)
            {
                continue;
            }
            let model = turn
                .pointer("/params/collaborationMode/settings/model")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let channel = turn
                .pointer("/params/modelProvider")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            for (index, item) in items.iter().enumerate() {
                if item.get("type").and_then(|v| v.as_str()) == Some("agentMessage")
                    && item.get("text").and_then(|v| v.as_str()) == Some("")
                    && !p
                        .items
                        .iter()
                        .any(|touch| touch.entity == entity && touch.index == index)
                {
                    if let Some(item_id) = item.get("id").and_then(|v| v.as_str()) {
                        changes.push(BodyChange::EmptyItem {
                            turn_id: id.to_owned(),
                            item_id: item_id.to_owned(),
                            model: model.clone(),
                            channel: channel.clone(),
                        });
                    }
                }
            }
            self.active.insert(entity, id.to_owned());
        }
        let changed_items: std::collections::HashSet<_> = p
            .items
            .iter()
            .filter(|touch| touch.structural)
            .map(|touch| touch.entity.clone())
            .collect();
        for entity in changed_items {
            let Some(turn_id) = self.active.get(&entity).cloned() else {
                continue;
            };
            let Some(items) = entities
                .get(&entity)
                .and_then(|turn| turn.get("items"))
                .and_then(|items| items.as_array())
            else {
                self.active.remove(&entity);
                changes.push(BodyChange::InvalidatedItem {
                    turn_id,
                    item_id: None,
                });
                continue;
            };
            let mut seen = std::collections::HashSet::new();
            let ambiguous =
                items
                    .iter()
                    .any(|item| match item.get("id").and_then(|id| id.as_str()) {
                        Some(id) if !id.is_empty() => !seen.insert(id),
                        _ => {
                            item.get("type").and_then(|kind| kind.as_str()) == Some("agentMessage")
                        }
                    });
            if ambiguous {
                self.active.remove(&entity);
                changes.push(BodyChange::InvalidatedItem {
                    turn_id,
                    item_id: None,
                });
            }
        }
        for touch in p.items {
            let Some(turn_id) = self.active.get(&touch.entity).cloned() else {
                continue;
            };
            if !self.references.contains(&touch.entity) {
                self.active.remove(&touch.entity);
                changes.push(BodyChange::InvalidatedItem {
                    turn_id,
                    item_id: None,
                });
                continue;
            }
            if touch.operation == "remove" {
                if let Some(before) = touch.before {
                    changes.push(BodyChange::InvalidatedItem {
                        turn_id,
                        item_id: Some(before.id),
                    });
                }
                continue;
            }
            let after = body_item(state, &touch.entity, touch.index);
            if touch.invalid {
                if let Some(before) = touch.before {
                    changes.push(BodyChange::InvalidatedItem {
                        turn_id,
                        item_id: Some(before.id),
                    });
                }
                continue;
            }
            match (touch.before, after) {
                (None, Some(after)) if touch.operation == "add" && after.text.is_empty() => {
                    let turn = &entities[&touch.entity];
                    let model = turn
                        .pointer("/params/collaborationMode/settings/model")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                    let channel = turn
                        .pointer("/params/modelProvider")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                    changes.push(BodyChange::EmptyItem {
                        turn_id,
                        item_id: after.id,
                        model,
                        channel,
                    });
                }
                (Some(before), Some(after))
                    if before.id == after.id && touch.operation != "remove" =>
                {
                    if let Some(suffix) = after.text.strip_prefix(&before.text) {
                        if !suffix.is_empty() {
                            changes.push(BodyChange::Append {
                                turn_id,
                                item_id: after.id,
                                text: suffix.to_owned(),
                            });
                        }
                    } else {
                        changes.push(BodyChange::InvalidatedItem {
                            turn_id,
                            item_id: Some(before.id),
                        });
                    }
                }
                (Some(before), _) => changes.push(BodyChange::InvalidatedItem {
                    turn_id,
                    item_id: Some(before.id),
                }),
                _ => {}
            }
        }
        for entity in p.turns {
            let Some(turn_id) = self.active.get(&entity).cloned() else {
                continue;
            };
            let status = entities
                .get(&entity)
                .and_then(|v| v.get("status"))
                .and_then(|v| v.as_str());
            if matches!(
                status,
                Some("completed" | "failed" | "interrupted" | "cancelled")
            ) {
                changes.push(BodyChange::TurnTerminal {
                    turn_id,
                    completed: status == Some("completed"),
                });
                self.active.remove(&entity);
            }
        }
        changes
    }
}

#[cfg(test)]
mod patch_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn reasoning_and_tool_updates_do_not_retire_body_turn() {
        let mut state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"reasoning","id":"r","summary":[{"text":""}]},{"type":"commandExecution","id":"c","status":"inProgress"}]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        for (index, tail, value) in [
            (
                0,
                vec![json!("summary"), json!(0), json!("text")],
                json!("synthetic reasoning"),
            ),
            (1, vec![json!("status")], json!("completed")),
        ] {
            let mut path = vec![
                json!("turnHistory"),
                json!("history"),
                json!("entitiesByKey"),
                json!("turn:x"),
                json!("items"),
                json!(index),
            ];
            path.extend(tail);
            let prepared = tracker.prepare(
                &state,
                &json!({"patches":[{"op":"replace","path":path,"value":value}]}),
            );
            if index == 0 {
                state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"][0]["summary"]
                    [0]["text"] = value;
            } else {
                state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"][1]["status"] =
                    value;
            }
            assert!(
                tracker.finish(&state, prepared).is_empty(),
                "non-body updates must not invalidate the turn"
            );
        }
        for field in [
            "completedItemIds",
            "commandExecutionStartedAtMsById",
            "hookRuns",
            "durationMs",
            "turnStartedAtMs",
            "finalAssistantStartedAtMs",
            "firstTurnWorkItemStartedAtMs",
            "aeonAssistantMessageStartedAtMsById",
            "agentMessageCompletedAtMsById",
            "diff",
            "localMetadata",
            "requestedReasoningEffort",
            "mcpAppModelContextAttachments",
            "automationKind",
            "automationNotificationDecision",
        ] {
            let change = json!({"patches":[{"op":"add","path":["turnHistory","history","entitiesByKey","turn:x",field],"value":{}}]});
            let prepared = tracker.prepare(&state, &change);
            state["turnHistory"]["history"]["entitiesByKey"]["turn:x"][field] = json!({});
            assert!(
                tracker.finish(&state, prepared).is_empty(),
                "observed bookkeeping fields must not invalidate the turn"
            );
        }
        let change = json!({"patches":[{"op":"add","path":["turnHistory","history","entitiesByKey","turn:x","items",2],"value":{"type":"agentMessage","id":"new","text":""}}]});
        let prepared = tracker.prepare(&state, &change);
        state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"agentMessage","id":"new","text":""}));
        assert!(tracker
            .finish(&state, prepared)
            .iter()
            .any(|e| matches!(e,BodyChange::EmptyItem{item_id,..} if item_id=="new")));
        for field in [
            "startedAtMs",
            "completedAtMs",
            "phase",
            "memoryCitation",
            "delivery",
            "questions",
        ] {
            let change = json!({"patches":[{"op":"add","path":["turnHistory","history","entitiesByKey","turn:x","items",2,field],"value":null}]});
            let prepared = tracker.prepare(&state, &change);
            state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"][2][field] =
                json!(null);
            assert!(
                tracker.finish(&state, prepared).is_empty(),
                "body metadata must not invalidate the turn"
            );
        }
        let prepared=tracker.prepare(&state,&json!({"patches":[{"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","status"],"value":"completed"}]}));
        state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["status"] = json!("completed");
        assert!(
            tracker.finish(&state, prepared).iter().any(|e| matches!(
                e,
                BodyChange::TurnTerminal {
                    completed: true,
                    ..
                }
            )),
            "completion remains observable after metadata updates"
        );
    }
    #[test]
    fn baseline_existing_turn_observes_only_new_empty_item() {
        let mut state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"agentMessage","id":"old","text":"existing"}]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        let change = json!({"patches":[{"op":"add","path":["turnHistory","history","entitiesByKey","turn:x","items",1],"value":{"type":"agentMessage","id":"new","text":""}}]});
        let prepared = tracker.prepare(&state, &change);
        state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"agentMessage","id":"new","text":""}));
        let events = tracker.finish(&state, prepared);
        assert!(events.iter().any(|event|matches!(event,BodyChange::EmptyItem{turn_id,item_id,..} if turn_id=="x" && item_id=="new")));
        assert!(!events
            .iter()
            .any(|event| matches!(event,BodyChange::EmptyItem{item_id,..} if item_id=="old")));
    }
    #[test]
    fn rebaseline_never_continues_old_item_but_finishes_new_item() {
        use crate::services::tps::body_observer::BodyObserver;
        for scenario in ["initial", "reconnect", "lost"] {
            let mut state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"agentMessage","id":"old","text":"already present"}]}}}}});
            let mut tracker = BodyPatchTracker::default();
            tracker.baseline(&state);
            let mut scope = CaptureScope {
                capture_generation: 1,
                owner_epoch: 1,
                owner_generation: 1,
                host_key: "h".into(),
                thread_key: "t".into(),
            };
            let mut observer = BodyObserver::default();
            if scenario != "initial" {
                observer.on_frame(BodyFrame {
                    scope: scope.clone(),
                    revision: 1,
                    clock: CaptureClock {
                        mono_ns: 1,
                        wall_ms: 1,
                    },
                    changes: vec![BodyChange::Baseline],
                });
                observer.on_frame(BodyFrame {
                    scope: scope.clone(),
                    revision: 2,
                    clock: CaptureClock {
                        mono_ns: 2,
                        wall_ms: 2,
                    },
                    changes: vec![BodyChange::EmptyItem {
                        turn_id: "x".into(),
                        item_id: "old".into(),
                        model: None,
                        channel: None,
                    }],
                });
                observer.on_frame(BodyFrame {
                    scope: scope.clone(),
                    revision: 3,
                    clock: CaptureClock {
                        mono_ns: 3,
                        wall_ms: 3,
                    },
                    changes: vec![BodyChange::Append {
                        turn_id: "x".into(),
                        item_id: "old".into(),
                        text: "already present".into(),
                    }],
                });
                if scenario == "lost" {
                    observer.invalidate(&scope);
                } else {
                    scope.owner_epoch += 1;
                }
            }
            observer.on_frame(BodyFrame {
                scope: scope.clone(),
                revision: 1,
                clock: CaptureClock {
                    mono_ns: 1,
                    wall_ms: 1,
                },
                changes: vec![BodyChange::Baseline],
            });
            for (step,patch) in [
                json!({"op":"add","path":["turnHistory","history","entitiesByKey","turn:x","items",1],"value":{"type":"agentMessage","id":"new","text":""}}),
                json!({"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","items",1,"text"],"value":"one"}),
                json!({"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","items",1,"text"],"value":"one two"}),
                json!({"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","status"],"value":"completed"}),
            ].into_iter().enumerate() {
                let prepared=tracker.prepare(&state,&json!({"patches":[patch]}));
                match step { 0=>state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"].as_array_mut().unwrap().push(json!({"type":"agentMessage","id":"new","text":""})), 1=>state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"][1]["text"]=json!("one"), 2=>state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"][1]["text"]=json!("one two"), _=>state["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["status"]=json!("completed") }
                let changes=tracker.finish(&state,prepared);
                let result=observer.on_frame(BodyFrame{scope:scope.clone(),revision:step as u64+2,clock:CaptureClock{mono_ns:(step as u64+2)*1000,wall_ms:step as i64+2},changes});
                if step==3 {assert_eq!(result.len(),1);assert_eq!(result[0].item_id,"new");assert_eq!(result[0].text,"one two");} else {assert!(result.is_empty());}
            }
        }
    }
    #[test]
    fn multiple_text_ops_in_one_frame_append_once() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"agentMessage","id":"i","text":"a"}]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        tracker.active.insert("turn:x".into(), "x".into());
        let change = json!({"patches":[{"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","items",0,"text"],"value":"ab"},{"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","items",0,"text"],"value":"abc"}]});
        let prepared = tracker.prepare(&state, &change);
        let mut after = state.clone();
        after["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"][0]["text"] =
            json!("abc");
        let events = tracker.finish(&after, prepared);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0],BodyChange::Append {text,..} if text=="bc"));
    }
    #[test]
    fn removed_canonical_reference_invalidates_active_turn() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        tracker.active.insert("turn:x".into(), "x".into());
        let change = json!({"patches":[{"op":"remove","path":["turnHistory","history","islands",0,"entries",0]}]});
        let prepared = tracker.prepare(&state, &change);
        let mut after = state.clone();
        after["turnHistory"]["history"]["islands"][0]["entries"] = json!([]);
        let events = tracker.finish(&after, prepared);
        assert!(events.iter().any(
            |e| matches!(e,BodyChange::InvalidatedItem{turn_id,item_id:None} if turn_id=="x")
        ));
    }
    #[test]
    fn error_item_invalidates_active_turn() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"agentMessage","id":"i","text":"a"}]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        tracker.active.insert("turn:x".into(), "x".into());
        let change = json!({"patches":[{"op":"add","path":["turnHistory","history","entitiesByKey","turn:x","items",1],"value":{"type":"error","id":"err"}}]});
        let prepared = tracker.prepare(&state, &change);
        let mut after = state.clone();
        after["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"error","id":"err"}));
        let events = tracker.finish(&after, prepared);
        assert!(events.iter().any(
            |e| matches!(e,BodyChange::InvalidatedItem{turn_id,item_id:None} if turn_id=="x")
        ));
    }
    #[test]
    fn new_turn_can_include_user_item_and_empty_agent_placeholder() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[]}],"entitiesByKey":{}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        let turn = json!({"turnId":"x","status":"inProgress","items":[{"type":"userMessage","id":"u"},{"type":"agentMessage","id":"i","text":""}]});
        let change = json!({"patches":[{"op":"add","path":["turnHistory","history","entitiesByKey","turn:x"],"value":turn},{"op":"add","path":["turnHistory","history","islands",0,"entries",0],"value":{"value":"turn:x"}}]});
        let prepared = tracker.prepare(&state, &change);
        let mut after = state.clone();
        after["turnHistory"]["history"]["entitiesByKey"]["turn:x"] = turn;
        after["turnHistory"]["history"]["islands"][0]["entries"] = json!([{"value":"turn:x"}]);
        let events = tracker.finish(&after, prepared);
        assert!(events.iter().any(|event| matches!(event, BodyChange::EmptyItem {turn_id,item_id,..} if turn_id == "x" && item_id == "i")));
    }
    #[test]
    fn duplicate_turn_identity_is_not_observable() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:old"}]}],"entitiesByKey":{"turn:old":{"turnId":"x","status":"completed","items":[]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        let change = json!({"patches":[{"op":"add","path":["turnHistory","history","entitiesByKey","turn:new"],"value":{"turnId":"x","status":"inProgress","items":[]}},{"op":"add","path":["turnHistory","history","islands",0,"entries",1],"value":{"value":"turn:new"}}]});
        let prepared = tracker.prepare(&state, &change);
        let mut after = state.clone();
        after["turnHistory"]["history"]["entitiesByKey"]["turn:new"] =
            json!({"turnId":"x","status":"inProgress","items":[]});
        after["turnHistory"]["history"]["islands"][0]["entries"]
            .as_array_mut()
            .unwrap()
            .push(json!({"value":"turn:new"}));
        tracker.finish(&after, prepared);
        assert!(!tracker.active.contains_key("turn:new"));
    }
    #[test]
    fn duplicate_item_identity_invalidates_turn() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"agentMessage","id":"i","text":"a"}]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        tracker.active.insert("turn:x".into(), "x".into());
        let change = json!({"patches":[{"op":"add","path":["turnHistory","history","entitiesByKey","turn:x","items",1],"value":{"type":"agentMessage","id":"i","text":""}}]});
        let prepared = tracker.prepare(&state, &change);
        let mut after = state.clone();
        after["turnHistory"]["history"]["entitiesByKey"]["turn:x"]["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"agentMessage","id":"i","text":""}));
        let events = tracker.finish(&after, prepared);
        assert!(events.iter().any(
            |e| matches!(e,BodyChange::InvalidatedItem{turn_id,item_id:None} if turn_id=="x")
        ));
    }
    #[test]
    fn temporary_budget_coalesces_repeated_changes_to_same_item() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"agentMessage","id":"i","text":"a"}]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        tracker.active.insert("turn:x".into(), "x".into());
        let op = json!({"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","items",0,"text"],"value":"ab"});
        let change = json!({"patches":vec![op;100]});
        assert!(
            tracker.temporary_bytes(&state, &change) < 100,
            "same item must not reserve 100 full copies"
        );
    }
    #[test]
    fn tool_text_patch_never_enters_body_temporary_copies() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"commandExecution","id":"tool","text":"tool output"}]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        tracker.active.insert("turn:x".into(), "x".into());
        let change = json!({"patches":[{"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","items",0,"text"],"value":"tool output changed"}]});
        assert_eq!(tracker.temporary_bytes(&state, &change), 0);
        assert!(tracker.prepare(&state, &change).items.is_empty());
    }
    #[test]
    fn oversized_agent_patch_is_detected_before_copying() {
        let state = json!({"turnHistory":{"history":{"isComplete":true,"islands":[{"entries":[{"value":"turn:x"}]}],"entitiesByKey":{"turn:x":{"turnId":"x","status":"inProgress","items":[{"type":"agentMessage","id":"i","text":""}]}}}}});
        let mut tracker = BodyPatchTracker::default();
        tracker.baseline(&state);
        tracker.active.insert("turn:x".into(), "x".into());
        let change = json!({"patches":[{"op":"replace","path":["turnHistory","history","entitiesByKey","turn:x","items",0,"text"],"value":"a".repeat(1024*1024+1)}]});
        assert!(tracker.exceeds_item_limit(&state, &change));
    }
}
