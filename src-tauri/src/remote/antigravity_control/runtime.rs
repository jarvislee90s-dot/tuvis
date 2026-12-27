use super::*;
use crate::services::antigravity_control::evidence::Target;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

static MANAGED: Mutex<Option<std::sync::Weak<Runtime>>> = Mutex::new(None);
// 消息票仅驻留当前进程。授权替换在启动门与写库锁内推进代际，避免 A→B→A 复活；
// 不清决定票、原动作登记或已可能投递的临时端。
static DEV_GRANT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
pub(crate) fn dev_grant_epoch() -> u64 {
    DEV_GRANT_EPOCH.load(Ordering::Acquire)
}
pub(crate) fn advance_dev_grant() {
    crate::services::antigravity_control::transport::invalidate_pending(None);
    DEV_GRANT_EPOCH.fetch_add(1, Ordering::AcqRel);
}

static EXITING: AtomicBool = AtomicBool::new(false);

pub(crate) fn shutdown() {
    {
        let _gate = crate::services::antigravity_control::transport::lock_launch_gate();
        EXITING.store(true, Ordering::Release);
        crate::services::antigravity_control::transport::invalidate_pending(None);
    }
    let current = MANAGED
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref()?.upgrade());
    if let Some(rt) = current {
        rt.close();
    }
    if !crate::services::antigravity_control::transport::cancel_client(None, Duration::from_secs(5))
    {
        log::warn!("Antigravity 客户端退出尚未确认");
    }
}

pub(crate) fn invalidate(device: Option<&str>) {
    let current = MANAGED
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref()?.upgrade());
    if let Some(rt) = current {
        rt.invalidate_tickets(device);
    }
}

pub(crate) async fn stop_owner(owner: tokio::task::Id) {
    let current = MANAGED
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref()?.upgrade());
    if let Some(rt) = current.filter(|r| r.owner == Some(owner)) {
        let _ = tokio::task::spawn_blocking(move || {
            // 监听退役与最终启动串行：启动门在外，监听槽/DB 在内；已创建客户端在门外回收。
            let launch_gate = crate::services::antigravity_control::transport::lock_launch_gate();
            rt.close();
            drop(launch_gate);
            if !crate::services::antigravity_control::transport::cancel_owned(
                Some(rt.epoch),
                None,
                Duration::from_secs(5),
            ) {
                log::warn!("Antigravity 临时客户端仍在回收");
            }
        })
        .await;
    }
}

enum BindState {
    Created,
    Existing,
    Busy,
}

pub(crate) struct Listener(pub Arc<Runtime>);
impl Listener {
    pub(crate) fn new(
        managed: bool,
        #[cfg(windows)] control: std::sync::Weak<
            super::super::windows_http_drain::HttpServeControl,
        >,
    ) -> Self {
        #[allow(unused_mut)]
        let mut rt = Runtime::new();
        if managed {
            rt.owner = tokio::task::try_id();
            if rt.owner.is_none() {
                rt.close();
            }
        }
        #[cfg(windows)]
        {
            rt.control = Some(control);
        }
        Self(Arc::new(rt))
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct MessageTicket {
    dev_grant_epoch: u64,
    expiry: Instant,
    session: String,
    target: Target,
    attach: bool,
    resume_revision: Option<i64>,
    generation: i64,
    // 仅普通消息视图可授予；管理票和内部认领票不能借临界状态变化取得新增资格。
    can_add: bool,
    /// 是否曾获得直发资格（`sendState=ready`）。非 ready 的视图票据不得凭窗口转闲升级为直发。
    direct_send: bool,
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestProbe {
    missed: std::sync::atomic::AtomicUsize,
    effect_entered: std::sync::atomic::AtomicUsize,
    follower_entered: std::sync::atomic::AtomicUsize,
}
#[cfg(test)]
impl TestProbe {
    pub(crate) fn reset(&self) {
        self.missed.store(0, Ordering::SeqCst);
        self.effect_entered.store(0, Ordering::SeqCst);
        self.follower_entered.store(0, Ordering::SeqCst);
    }
    pub(crate) fn note_missed(&self) {
        self.missed.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn note_effect(&self) {
        self.effect_entered.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn note_follower(&self) {
        self.follower_entered.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn missed(&self) -> usize {
        self.missed.load(Ordering::SeqCst)
    }
    pub(crate) fn effect_entered(&self) -> usize {
        self.effect_entered.load(Ordering::SeqCst)
    }
    pub(crate) fn follower_entered(&self) -> usize {
        self.follower_entered.load(Ordering::SeqCst)
    }
}

type InflightActions = HashMap<(String, String, String), Arc<(Mutex<FlightState>, Condvar)>>;

pub(crate) struct Runtime {
    signal: tokio::sync::Notify,
    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    pub(in crate::remote) pretool: super::pretool::Hub,
    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    pretool_tickets: Mutex<HashMap<String, (String, super::pretool::Review)>>,
    pub epoch: u64,
    owner: Option<tokio::task::Id>,
    open: AtomicBool,
    acceptance: Mutex<()>,
    sweep: Mutex<()>,
    store: std::sync::OnceLock<pairing::DeviceStore>,
    #[cfg(windows)]
    control: Option<std::sync::Weak<super::super::windows_http_drain::HttpServeControl>>,
    tool_grants: Mutex<HashMap<String, (i64, Instant)>>,
    tickets: Mutex<HashMap<String, MessageTicket>>,
    app_tickets: Mutex<
        HashMap<
            String,
            (
                Instant,
                String,
                crate::services::antigravity_control::app::AppTarget,
            ),
        >,
    >,
    decision_tickets: Mutex<HashMap<String, (Instant, String, DecisionTicket)>>,
    rates: Mutex<HashMap<String, (Instant, u32)>>,
    upload_rates: Mutex<HashMap<String, (Instant, u32)>>,
    // 同设备/主机/动作 ID 的短时在途登记归并；等待者不占数据库或启动门。
    inflight_actions: Mutex<InflightActions>,
    #[cfg(test)]
    pub after_view: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    pub fixture: Option<Fixture>,
    #[cfg(test)]
    pub app_fixture: Option<AppFixture>,
    #[cfg(test)]
    pub decisions_only: bool,
    #[cfg(test)]
    pub pending_fixture: Option<Arc<PendingFixture>>,
    #[cfg(test)]
    pub mode_fixture: Option<Arc<ModeFixture>>,
    #[cfg(test)]
    pub upload_writes: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(test)]
    pub(crate) test_probe: TestProbe,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DecisionTicket {
    pub host: String,
    pub device: String,
    pub pairing: u64,
    pub listener: u64,
    pub form: ProcessForm,
    pub scope: String,
    pub view_id: String,
    pub turn: String,
    pub turn_epoch: i64,
    pub steer: Option<(&'static str, String)>,
    pub allowed_ops: Vec<crate::services::antigravity_control::Operation>,
    #[cfg(test)]
    pub shared_target: super::dispatch::DecisionTarget,
    pub mode_options: Vec<String>,
    pub pending_digest: Option<String>,
    pub mode_before: Option<String>,
    pub pending_key: Option<(String, String, String)>,
    pub mode_revision: Option<String>,
}

#[cfg(test)]
pub(crate) struct PendingFixture {
    pub form: ProcessForm,
    pub scope: String,
    pub view_id: String,
    pub turn: String,
    pub extra_views: Mutex<Vec<String>>,
    pub proven_ops: Mutex<Vec<crate::services::antigravity_control::Operation>>,
    pub pending: Mutex<Option<Pending>>,
    pub shadow_file: Option<std::path::PathBuf>,
    pub write_count: std::sync::atomic::AtomicUsize,
    pub reject_count: std::sync::atomic::AtomicUsize,
    pub outcome: Mutex<Option<crate::services::antigravity_control::receipt::Outcome>>,
    pub decide_calls: std::sync::atomic::AtomicUsize,
    pub delayed: AtomicBool,
    pub result_fault: Mutex<Option<&'static str>>,
    pub links: Mutex<HashMap<String, super::pending::DecisionLink>>,
    pub before_accept: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[cfg(test)]
impl PendingFixture {
    pub(crate) fn new(
        form: ProcessForm,
        scope: String,
        view_id: String,
        turn: String,
        proven_ops: Vec<crate::services::antigravity_control::Operation>,
        pending: Option<Pending>,
        shadow_file: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            form,
            scope,
            view_id,
            turn,
            extra_views: Default::default(),
            proven_ops: Mutex::new(proven_ops),
            pending: Mutex::new(pending),
            shadow_file,
            write_count: Default::default(),
            reject_count: Default::default(),
            outcome: Default::default(),
            decide_calls: Default::default(),
            delayed: AtomicBool::new(false),
            result_fault: Default::default(),
            links: Mutex::default(),
            before_accept: Mutex::default(),
        }
    }
}

#[cfg(test)]
pub(crate) struct ModeFixture {
    pub scope: String,
    pub view_id: String,
    pub turn: String,
    pub proven: Mutex<bool>,
    pub busy: Mutex<bool>,
    pub safe_options: Vec<String>,
    pub current_mode: Mutex<Option<String>>,
    pub modes: Mutex<Vec<String>>,
    pub mode_revision: Mutex<String>,
    pub switch_count: std::sync::atomic::AtomicUsize,
    pub next_turn_mode: Mutex<Option<String>>,
    pub delayed: AtomicBool,
    pub result_fault: Mutex<Option<&'static str>>,
    pub links: Mutex<HashMap<String, super::pending::DecisionLink>>,
    pub before_accept: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[cfg(test)]
impl ModeFixture {
    pub(crate) fn new(
        scope: String,
        view_id: String,
        turn: String,
        proven: bool,
        current_mode: Option<String>,
        modes: Vec<String>,
        mode_revision: String,
    ) -> Self {
        Self {
            scope,
            view_id,
            turn: turn.clone(),
            proven: Mutex::new(proven),
            busy: Mutex::new(false),
            safe_options: vec!["normal".into(), "plan".into()],
            current_mode: Mutex::new(current_mode.clone()),
            modes: Mutex::new(modes),
            mode_revision: Mutex::new(mode_revision),
            switch_count: Default::default(),
            next_turn_mode: Mutex::new(current_mode),
            delayed: AtomicBool::new(false),
            result_fault: Default::default(),
            links: Mutex::default(),
            before_accept: Mutex::default(),
        }
    }
}
#[cfg(test)]
#[derive(Default)]
pub(crate) struct AppBoard {
    state: &'static str,
    revision: u64,
}

#[cfg(test)]
impl AppBoard {
    pub(crate) fn set(&mut self, state: &'static str) {
        self.revision += 1;
        self.state = state;
    }

    pub(crate) fn state(&self) -> &'static str {
        self.state
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }
}

#[cfg(test)]
pub(crate) struct AppFixture {
    pub board: Arc<Mutex<AppBoard>>,
    pub after_observe: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub before_reserve: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub original: crate::services::antigravity_control::app::AppTarget,
    pub metadata: Mutex<Vec<u8>>,
    pub calls: Arc<std::sync::atomic::AtomicUsize>,
    pub target: Mutex<crate::services::antigravity_control::app::AppTarget>,
    pub busy: Arc<Mutex<bool>>,
    pub pending: Arc<Mutex<bool>>,
    pub supported: Arc<AtomicBool>,
    pub delayed: AtomicBool,
    pub dir: std::path::PathBuf,
    pub links: Mutex<
        HashMap<
            String,
            (
                crate::services::antigravity_control::app::AppTarget,
                crate::services::antigravity_control::receipt::Link,
            ),
        >,
    >,
    pub before_submit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}
#[cfg(test)]
pub(crate) struct Fixture {
    pub stop: super::dispatch::turn_stop::StopFixture,
    pub sweeps: std::sync::atomic::AtomicU64,
    pub progress: Mutex<crate::services::antigravity_control::queue::Progress>,
    pub target: Mutex<Target>,
    pub extra_views: Mutex<HashMap<u32, Target>>,
    pub closed_views: Mutex<std::collections::HashSet<u32>>,
    pub queue: Mutex<bool>,
    pub attach: AtomicBool,
    pub upload_writes: Arc<std::sync::atomic::AtomicU64>,
    pub before_issue: Mutex<Option<Box<dyn FnOnce(&std::path::Path) + Send>>>,
    pub busy: Arc<Mutex<bool>>,
    pub child: Arc<Mutex<bool>>,
    pub dir: std::path::PathBuf,
    pub reads: std::sync::atomic::AtomicU64,
    pub received: Mutex<Vec<Vec<String>>>,
    pub count: std::sync::atomic::AtomicU64,
    pub before_claim: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub before_guard: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub before_reserve: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub before_submit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub delayed: AtomicBool,
    pub links:
        Mutex<HashMap<String, (Target, crate::services::antigravity_control::receipt::Link)>>,
}
// 签发证明仅能在活票丢失后核对拒绝记录归属；派发必须命中当前监听的活票。
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

fn origin_tag(actor: &str, host: &str, sid: &str, paired: u64, nonce: &str) -> Hmac<Sha256> {
    static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(rand::random);
    let mut mac = Hmac::<Sha256>::new_from_slice(KEY.as_ref()).expect("HMAC key");
    mac.update(
        ledger::digest(
            "ticket-owner",
            &[actor, host, sid, &paired.to_string(), nonce],
        )
        .as_bytes(),
    );
    mac
}
pub(super) fn issued_for(token: &str, actor: &str, host: &str, sid: &str, paired: u64) -> bool {
    let Some((nonce, tag)) = token.split_once('.') else {
        return false;
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(tag) else {
        return false;
    };
    origin_tag(actor, host, sid, paired, nonce)
        .verify_slice(&bytes)
        .is_ok()
}
#[derive(Default)]
pub(super) struct FlightState {
    done: bool,
    registered: bool,
}
pub(super) enum FollowerState {
    Registered,
    Waited,
    Pending,
}
pub(super) enum ActionFlightEntry {
    Leader(ActionFlight),
    /// 跟随者仅取得等待句柄；不得持数据库/启动门，也不得晋升为执行者。
    Follower(ActionFollower),
}

pub(super) struct ActionFollower {
    flight: Arc<(Mutex<FlightState>, Condvar)>,
}
impl ActionFollower {
    /// 单次短等观察首个请求是否已登记、已结束，或仍待处理。
    pub(super) fn poll(&self, timeout: Duration) -> FollowerState {
        let mut state = self
            .flight
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.registered {
            return FollowerState::Registered;
        }
        if state.done {
            return FollowerState::Waited;
        }
        if timeout.is_zero() {
            return FollowerState::Pending;
        }
        let next = match self.flight.1.wait_timeout(state, timeout) {
            Ok((next, _)) => next,
            Err(poisoned) => poisoned.into_inner().0,
        };
        state = next;
        if state.registered {
            FollowerState::Registered
        } else if state.done {
            FollowerState::Waited
        } else {
            FollowerState::Pending
        }
    }
}

/// 首个请求持有唯一登记权；登记后立即唤醒跟随者仅做只读核对，Drop 时唤醒剩余等待者。
/// 跟随者不持有数据库连接或启动门。
pub(super) struct ActionFlight {
    rt: Arc<Runtime>,
    key: (String, String, String),
    flight: Arc<(Mutex<FlightState>, Condvar)>,
}

impl ActionFlight {
    /// 原动作登记事务已提交（或已存在原动作）后唤醒跟随者，不等待后续执行完成。
    pub(super) fn registered(&self) {
        let mut state = self
            .flight
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.registered {
            state.registered = true;
            self.flight.1.notify_all();
        }
    }
}

impl Drop for ActionFlight {
    fn drop(&mut self) {
        if let Ok(mut map) = self.rt.inflight_actions.lock() {
            if map
                .get(&self.key)
                .is_some_and(|current| Arc::ptr_eq(current, &self.flight))
            {
                map.remove(&self.key);
            }
        }
        let mut state = self
            .flight
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.done = true;
        self.flight.1.notify_all();
    }
}

pub(super) fn enter_action(rt: &Arc<Runtime>, key: (String, String, String)) -> ActionFlightEntry {
    let mut map = match rt.inflight_actions.lock() {
        Ok(map) => map,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(flight) = map.get(&key).cloned() {
        drop(map);
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        crate::r6_harness::flow::flight_waiter_entered();
        return ActionFlightEntry::Follower(ActionFollower { flight });
    }
    let flight = Arc::new((Mutex::new(FlightState::default()), Condvar::new()));
    map.insert(key.clone(), flight.clone());
    drop(map);
    ActionFlightEntry::Leader(ActionFlight {
        rt: Arc::clone(rt),
        key,
        flight,
    })
}

impl Runtime {
    pub(crate) fn new() -> Self {
        Self {
            signal: Default::default(),
            #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
            pretool: Default::default(),
            #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
            pretool_tickets: Default::default(),
            owner: None,
            epoch: rand::random::<u64>().max(1),
            open: AtomicBool::new(true),
            acceptance: Mutex::new(()),
            sweep: Mutex::new(()),
            store: Default::default(),
            tool_grants: Mutex::default(),
            tickets: Mutex::default(),
            app_tickets: Mutex::default(),
            decision_tickets: Mutex::default(),
            rates: Mutex::default(),
            upload_rates: Mutex::default(),
            inflight_actions: Mutex::default(),
            #[cfg(windows)]
            control: None,
            #[cfg(test)]
            after_view: Default::default(),
            #[cfg(test)]
            fixture: None,
            #[cfg(test)]
            app_fixture: None,
            #[cfg(test)]
            decisions_only: false,
            #[cfg(test)]
            pending_fixture: None,
            #[cfg(test)]
            mode_fixture: None,
            #[cfg(test)]
            upload_writes: Default::default(),
            #[cfg(test)]
            test_probe: Default::default(),
        }
    }
    /// 与登记事务共用短同步边界：调用方持有时，登记不会在签票/读取资格之间插入。
    pub(super) fn registration_boundary(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, ()>, StatusCode> {
        let guard = self.acceptance.lock().map_err(|_| BUSY)?;
        self.current()?;
        Ok(guard)
    }

    pub(super) fn invalidate_tickets(&self, device: Option<&str>) {
        // 与最终启动边界串行：撤权先取启动门（可重入，避免复核路径自锁），再清票据并回收。
        let _launch_gate = crate::services::antigravity_control::transport::lock_launch_gate();
        if let Ok(mut tickets) = self.tickets.lock() {
            tickets.retain(|_, v| device.is_some_and(|id| id != v.target.device));
        }
        if let Ok(mut tickets) = self.app_tickets.lock() {
            tickets.retain(|_, (_, _, v)| device.is_some_and(|id| id != v.device));
        }
        #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
        if let Ok(mut tickets) = self.pretool_tickets.lock() {
            tickets.retain(|_, (owner, _)| device.is_some_and(|id| id != owner));
        }
        if let Ok(mut tickets) = self.decision_tickets.lock() {
            tickets.retain(|_, (_, _, v)| device.is_some_and(|id| id != v.device));
        }
        if let Some(pending) =
            crate::services::antigravity_control::transport::stop_owned(Some(self.epoch), device)
        {
            std::thread::spawn(move || {
                if !pending.wait(Duration::from_secs(5)) {
                    log::warn!("Antigravity 客户端清退尚未确认");
                }
            });
        }
    }
    pub(super) fn bind_tool_grant(&self, token: &str, epoch: i64) -> Result<(), StatusCode> {
        let mut grants = self.tool_grants.lock().map_err(|_| BUSY)?;
        let now = Instant::now();
        grants.retain(|_, (_, end)| *end > now);
        if grants.len() >= 4096 {
            return Err(BUSY);
        }
        grants.insert(token.into(), (epoch, now + Duration::from_secs(90)));
        Ok(())
    }
    pub(super) fn launch_expiry(&self, token: &str) -> Option<Instant> {
        let expiry = self.tickets.lock().ok()?.get(token)?.expiry;
        let tool = self.tool_grants.lock().ok()?.get(token)?.1;
        Some(expiry.min(tool))
    }
    pub(super) fn tool_granted(
        &self,
        c: &rusqlite::Connection,
        token: &str,
    ) -> rusqlite::Result<bool> {
        let generation = ledger::tool_epoch(c)?;
        Ok(self
            .tool_grants
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?
            .get(token)
            .is_some_and(|(issued, end)| *issued == generation && *end > Instant::now()))
    }
    pub(crate) fn wake(&self) {
        self.signal.notify_one();
    }
    pub(crate) fn close(&self) {
        self.close_epoch(self.epoch);
    }
    fn bind_store(&self, store: &pairing::DeviceStore) -> bool {
        if let Some(bound) = self.store.get() {
            return self.current().is_ok()
                && match (bound, store) {
                    (pairing::DeviceStore::Global, pairing::DeviceStore::Global) => true,
                    (pairing::DeviceStore::Owned(a), pairing::DeviceStore::Owned(b)) => {
                        Arc::ptr_eq(a, b)
                    }
                    _ => false,
                };
        }
        let ok = matches!(
            self.try_bind(store),
            Ok(BindState::Created | BindState::Existing)
        );
        if !ok {
            self.close();
        }
        ok
    }
    // 只有未进入回调的库互斥争用、或监听绑定事务回滚后的 SQLite busy 可以重新尝试。
    fn try_bind(&self, store: &pairing::DeviceStore) -> Result<BindState, ()> {
        let _gate = crate::services::antigravity_control::transport::lock_launch_gate();
        let mut missed = false;
        let result = self.accept_turn(store, &mut missed, |c| {
            if let Some(bound) = self.store.get() {
                let same = match (bound, store) {
                    (pairing::DeviceStore::Global, pairing::DeviceStore::Global) => true,
                    (pairing::DeviceStore::Owned(a), pairing::DeviceStore::Owned(b)) => {
                        Arc::ptr_eq(a, b)
                    }
                    _ => false,
                };
                return Ok(same.then_some(BindState::Existing));
            }
            ledger::listener_change(c, self.epoch, true)?;
            self.store
                .set(store.clone())
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(Some(BindState::Created))
        });
        match result {
            Ok(Some(bound)) => Ok(bound),
            Ok(None) if missed => Ok(BindState::Busy),
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                Ok(BindState::Busy)
            }
            _ => Err(()),
        }
    }
    pub(crate) fn close_epoch(&self, epoch: u64) {
        if epoch != self.epoch {
            return;
        }
        // 与最终启动串行：退役监听代际先取启动门（可重入），再关闭接受资格。
        let _launch_gate = crate::services::antigravity_control::transport::lock_launch_gate();
        let guard = self.acceptance.lock().unwrap_or_else(|e| e.into_inner());
        if !self.open.swap(false, Ordering::AcqRel) {
            return;
        }
        drop(guard);
        #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
        self.pretool.stop();
        if self.owner.is_some() {
            crate::services::antigravity_control::transport::cancel_owned(
                Some(epoch),
                None,
                Duration::ZERO,
            );
        }
        if let Some(store) = self.store.get() {
            let retire = move |c: &rusqlite::Connection| ledger::listener_change(c, epoch, false);
            if let Ok(None) = store.try_available(retire) {
                let store = store.clone();
                std::thread::spawn(move || {
                    let _ = store.with(retire);
                });
            }
        }
        self.signal.notify_waiters();
        self.wake();
    }
    pub(super) fn current(&self) -> Result<(), StatusCode> {
        // stop 从槽中取走句柄即撤销资格，无需等 abort future 真正 drop。
        if let Some(owner) = self.owner {
            if EXITING.load(Ordering::Acquire) {
                return Err(STALE);
            }
            let slot = super::super::SERVER_HANDLE.lock().map_err(|_| BUSY)?;
            if !slot
                .as_ref()
                .is_some_and(|handle| handle.task.inner().id() == owner && !handle.is_finished())
            {
                return Err(STALE);
            }
        }
        #[cfg(windows)]
        if self
            .control
            .as_ref()
            .is_some_and(|c| c.upgrade().is_none_or(|c| c.shutdown_requested()))
        {
            return Err(STALE);
        }
        self.open.load(Ordering::Acquire).then_some(()).ok_or(STALE)
    }
    /// 只在首次登记尚未进入回调、且已经释放目标和监听锁后调用。
    /// 这里只等待连接空闲，不保留许可。调用者必须重新观察和授权后再竞争。
    pub(super) fn wait_for_registration(
        &self,
        store: &pairing::DeviceStore,
    ) -> Result<(), StatusCode> {
        let start = Instant::now();
        loop {
            self.current()?;
            if store.try_available(|_| ()).map_err(|_| BUSY)?.is_some() {
                return Ok(());
            }
            if start.elapsed() >= Duration::from_millis(40) {
                return Err(BUSY);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// 首次接收与撤销串行。监听槽 → Windows setup → 配对库，回调禁止重入或执行外部 I/O。
    pub(super) fn accept<T>(
        &self,
        store: &pairing::DeviceStore,
        effect: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<Option<T>>,
    ) -> rusqlite::Result<Option<T>> {
        self.accept_in(&super::super::SERVER_HANDLE, store, &mut false, effect)
    }

    /// 只标记 try_with 没拿到库的情况。监听失效、回调拒绝及提交错误均不设置此标记。
    pub(super) fn accept_turn<T>(
        &self,
        store: &pairing::DeviceStore,
        missed: &mut bool,
        effect: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<Option<T>>,
    ) -> rusqlite::Result<Option<T>> {
        self.accept_in(&super::super::SERVER_HANDLE, store, missed, effect)
    }
    fn accept_in<T>(
        &self,
        slot: &Mutex<super::super::ServerHandleSlot>,
        store: &pairing::DeviceStore,
        missed: &mut bool,
        effect: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<Option<T>>,
    ) -> rusqlite::Result<Option<T>> {
        let _accept = self
            .acceptance
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if !self.open.load(Ordering::Acquire) {
            return Ok(None);
        }
        let _owner = if let Some(owner) = self.owner {
            if EXITING.load(Ordering::Acquire) {
                return Ok(None);
            }
            let guard = slot.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            if !guard
                .as_ref()
                .is_some_and(|handle| handle.task.inner().id() == owner && !handle.is_finished())
            {
                return Ok(None);
            }
            Some(guard)
        } else {
            None
        };
        // 仅未取得连接时确定 effect 根本没有被调用。退出所有守卫后由原 Fresh
        // 正常结算 notSent。回调内部的错误原样上抛，不据此推断未提交。
        let run = || {
            store
                .try_available(|c| {
                    ledger::without_wait(c, || {
                        if !ledger::control_ready(c, matches!(store, pairing::DeviceStore::Global))?
                        {
                            return Ok(None);
                        }
                        if self.store.get().is_some() && !ledger::owns_listener(c, self.epoch)? {
                            return Ok(None);
                        }
                        effect(c)
                    })
                })
                .map_err(|_| rusqlite::Error::InvalidQuery)?
                .unwrap_or_else(|| {
                    *missed = true;
                    Ok(None)
                })
        };
        #[cfg(windows)]
        if let Some(weak) = &self.control {
            let Some(control) = weak.upgrade() else {
                return Ok(None);
            };
            return control.while_running(run).unwrap_or(Ok(None));
        }
        run()
    }
    fn throttle_bucket(
        bucket: &Mutex<HashMap<String, (Instant, u32)>>,
        actor: &str,
    ) -> Result<(), StatusCode> {
        let mut rates = bucket.lock().map_err(|_| BUSY)?;
        rates.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(10));
        if rates.len() >= 1024 && !rates.contains_key(actor) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let (_, n) = rates.entry(actor.into()).or_insert((Instant::now(), 0));
        if *n >= 20 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        *n += 1;
        Ok(())
    }
    pub(super) fn throttle(&self, actor: &str) -> Result<(), StatusCode> {
        Self::throttle_bucket(&self.rates, actor)
    }
    pub(super) fn throttle_upload(&self, actor: &str) -> Result<(), StatusCode> {
        Self::throttle_bucket(&self.upload_rates, actor)
    }
    pub(super) fn issue_view(
        &self,
        sid: &str,
        t: Target,
        queue: bool,
        attach: bool,
    ) -> Result<String, StatusCode> {
        self.issue_message_ticket(sid, t, queue, attach, 0, false)
    }

    pub(super) fn issue_message_ticket(
        &self,
        sid: &str,
        t: Target,
        queue: bool,
        attach: bool,
        generation: i64,
        can_add: bool,
    ) -> Result<String, StatusCode> {
        self.issue_scoped_message_ticket(sid, t, queue, attach, generation, can_add, true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn issue_scoped_message_ticket(
        &self,
        sid: &str,
        t: Target,
        queue: bool,
        attach: bool,
        generation: i64,
        can_add: bool,
        direct_send: bool,
    ) -> Result<String, StatusCode> {
        let _launch_gate = crate::services::antigravity_control::transport::lock_launch_gate();
        let mut tickets = self.tickets.lock().map_err(|_| BUSY)?;
        tickets.retain(|_, ticket| {
            ticket.dev_grant_epoch == dev_grant_epoch() && ticket.expiry > Instant::now()
        });
        if tickets.len() >= 1024 {
            return Err(BUSY);
        }
        let nonce = format!(
            "{}-{}",
            if queue { "q" } else { "s" },
            URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>())
        );
        let tag = origin_tag(&t.device, &t.host, sid, t.pairing, &nonce)
            .finalize()
            .into_bytes();
        let token = format!("{nonce}.{}", URL_SAFE_NO_PAD.encode(tag));
        tickets.insert(
            token.clone(),
            MessageTicket {
                dev_grant_epoch: dev_grant_epoch(),
                expiry: Instant::now() + Duration::from_secs(90),
                session: sid.into(),
                target: t,
                attach,
                resume_revision: None,
                generation,
                can_add,
                direct_send,
            },
        );
        Ok(token)
    }
    #[cfg(any(
        test,
        all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")
    ))]
    pub(crate) fn expire_for_test(&self, token: &str) {
        self.tickets.lock().unwrap().get_mut(token).unwrap().expiry = Instant::now();
    }
    #[cfg(test)]
    pub(crate) fn expire_decision_for_test(&self, token: &str) {
        self.decision_tickets
            .lock()
            .unwrap()
            .get_mut(token)
            .unwrap()
            .0 = Instant::now();
    }
    pub(super) fn lookup(&self, sid: &str, token: &str) -> Result<Target, StatusCode> {
        self.current()?;
        self.ticket(sid, token)
    }
    pub(super) fn ticket(&self, sid: &str, token: &str) -> Result<Target, StatusCode> {
        self.ticket_for(sid, token, false)
    }
    pub(super) fn deny_direct_send(&self, token: &str) {
        if let Ok(mut m) = self.tickets.lock() {
            if let Some(t) = m.get_mut(token) {
                t.direct_send = false;
            }
        }
    }

    pub(super) fn can_direct_send(&self, token: &str) -> bool {
        self.tickets
            .lock()
            .ok()
            .and_then(|m| {
                m.get(token).map(|t| {
                    t.dev_grant_epoch == dev_grant_epoch()
                        && t.expiry > Instant::now()
                        && t.direct_send
                })
            })
            .unwrap_or(false)
    }

    pub(super) fn can_add_message(&self, token: &str) -> bool {
        self.tickets.lock().ok().is_some_and(|tickets| {
            tickets.get(token).is_some_and(|ticket| {
                ticket.dev_grant_epoch == dev_grant_epoch()
                    && ticket.can_add
                    && ticket.expiry > Instant::now()
            })
        })
    }

    pub(super) fn turn_epoch(&self, token: &str) -> Option<i64> {
        self.tickets
            .lock()
            .ok()?
            .get(token)
            .map(|entry| entry.generation)
    }

    // 保留决定票及其物理视图。移除同 token 的普通票，清卡不能重新授权。
    pub(super) fn revoke_message_ticket(&self, token: &str) -> Result<(), StatusCode> {
        self.tickets.lock().map_err(|_| BUSY)?.remove(token);
        Ok(())
    }

    // 仅真实返回停止恢复入口的视图，才可确认其当时展示的队列修订。
    pub(super) fn bind_resume(&self, token: &str, revision: &str) -> Result<(), StatusCode> {
        let mut tickets = self.tickets.lock().map_err(|_| BUSY)?;
        tickets.get_mut(token).ok_or(STALE)?.resume_revision =
            Some(revision.parse().map_err(|_| STALE)?);
        Ok(())
    }
    pub(super) fn resume_revision(&self, token: &str) -> Option<i64> {
        self.tickets.lock().ok()?.get(token)?.resume_revision
    }
    pub(super) fn upload_deadline(&self, token: &str) -> Result<Instant, StatusCode> {
        self.tickets
            .lock()
            .map_err(|_| BUSY)?
            .get(token)
            .filter(|ticket| ticket.attach && ticket.can_add)
            .map(|ticket| ticket.expiry)
            .ok_or(STALE)
    }

    pub(super) fn ticket_for(
        &self,
        sid: &str,
        token: &str,
        attach: bool,
    ) -> Result<Target, StatusCode> {
        self.tickets
            .lock()
            .map_err(|_| BUSY)?
            .get(token)
            .filter(|ticket| {
                ticket.dev_grant_epoch == dev_grant_epoch()
                    && ticket.expiry > Instant::now()
                    && ticket.session == sid
            })
            .map(|ticket| {
                if !attach || ticket.attach {
                    Ok(ticket.target.clone())
                } else {
                    Err(DENIED)
                }
            })
            .transpose()?
            .ok_or(STALE)
    }

    pub(super) fn issue_app_view(
        &self,
        sid: &str,
        t: crate::services::antigravity_control::app::AppTarget,
    ) -> Result<String, StatusCode> {
        let mut tickets = self.app_tickets.lock().map_err(|_| BUSY)?;
        tickets.retain(|_, (end, ..)| *end > Instant::now());
        if tickets.len() >= 1024 {
            return Err(BUSY);
        }
        let nonce = format!("a-{}", URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>()));
        let tag = origin_tag(&t.device, &t.host, sid, t.pairing, &nonce)
            .finalize()
            .into_bytes();
        let token = format!("{nonce}.{}", URL_SAFE_NO_PAD.encode(tag));
        tickets.insert(
            token.clone(),
            (Instant::now() + Duration::from_secs(90), sid.into(), t),
        );
        Ok(token)
    }

    #[cfg(test)]
    pub(crate) fn expire_app_ticket(&self, token: &str) {
        self.app_tickets.lock().unwrap().get_mut(token).unwrap().0 = Instant::now();
    }

    pub(super) fn lookup_app(
        &self,
        sid: &str,
        token: &str,
    ) -> Result<crate::services::antigravity_control::app::AppTarget, StatusCode> {
        self.current()?;
        self.app_ticket(sid, token)
    }

    pub(super) fn app_ticket(
        &self,
        sid: &str,
        token: &str,
    ) -> Result<crate::services::antigravity_control::app::AppTarget, StatusCode> {
        self.app_tickets
            .lock()
            .map_err(|_| BUSY)?
            .get(token)
            .filter(|(end, s, ..)| *end > Instant::now() && s == sid)
            .map(|(_, _, t)| t.clone())
            .ok_or(STALE)
    }

    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    pub(super) fn issue_pretool(
        &self,
        actor: &str,
        host: &str,
        sid: &str,
        review: super::pretool::Review,
    ) -> Result<String, StatusCode> {
        self.current()?;
        let mut tickets = self.pretool_tickets.lock().map_err(|_| BUSY)?;
        let now = Instant::now();
        tickets.retain(|_, (_, r)| r.expires_at > now);
        if review.expires_at <= now {
            return Err(STALE);
        }
        if tickets.len() >= 1024 {
            return Err(BUSY);
        }
        let nonce = format!(
            "d-pretool-{}",
            URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>())
        );
        let tag = origin_tag(actor, host, sid, review.pairing, &nonce)
            .finalize()
            .into_bytes();
        let token = format!("{nonce}.{}", URL_SAFE_NO_PAD.encode(tag));
        tickets.insert(token.clone(), (actor.into(), review));
        Ok(token)
    }

    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    pub(super) fn pretool_review(
        &self,
        token: &str,
    ) -> Result<Option<super::pretool::Review>, StatusCode> {
        self.current()?;
        Ok(self
            .pretool_tickets
            .lock()
            .map_err(|_| BUSY)?
            .get(token)
            .filter(|(_, r)| r.expires_at > Instant::now())
            .map(|(_, r)| r.clone()))
    }

    pub(super) fn issue_decision_view(
        &self,
        sid: &str,
        t: DecisionTicket,
    ) -> Result<String, StatusCode> {
        let mut tickets = self.decision_tickets.lock().map_err(|_| BUSY)?;
        tickets.retain(|_, (end, ..)| *end > Instant::now());
        if tickets.len() >= 1024 {
            return Err(BUSY);
        }
        let nonce = format!("d-{}", URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>()));
        let tag = origin_tag(&t.device, &t.host, sid, t.pairing, &nonce)
            .finalize()
            .into_bytes();
        let token = format!("{nonce}.{}", URL_SAFE_NO_PAD.encode(tag));
        tickets.insert(
            token.clone(),
            (Instant::now() + Duration::from_secs(90), sid.into(), t),
        );
        Ok(token)
    }

    /// 在已有 CLI `s-`/`q-` 视图票据上关联决定/模式资格，不覆写原 `view.binding`。
    pub(super) fn attach_decision_ticket(
        &self,
        token: &str,
        sid: &str,
        t: DecisionTicket,
    ) -> Result<(), StatusCode> {
        let deadline = self
            .tickets
            .lock()
            .map_err(|_| BUSY)?
            .get(token)
            .filter(|ticket| {
                ticket.dev_grant_epoch == dev_grant_epoch()
                    && ticket.expiry > Instant::now()
                    && ticket.session == sid
            })
            .map(|ticket| ticket.expiry)
            .ok_or(STALE)?;
        let mut tickets = self.decision_tickets.lock().map_err(|_| BUSY)?;
        tickets.retain(|_, (end, ..)| *end > Instant::now());
        if tickets.len() >= 1024 && !tickets.contains_key(token) {
            return Err(BUSY);
        }
        tickets.insert(token.to_string(), (deadline, sid.into(), t));
        Ok(())
    }

    pub(super) fn lookup_decision(
        &self,
        sid: &str,
        token: &str,
    ) -> Result<DecisionTicket, StatusCode> {
        self.current()?;
        self.decision_ticket(sid, token)
    }

    pub(super) fn decision_ticket(
        &self,
        sid: &str,
        token: &str,
    ) -> Result<DecisionTicket, StatusCode> {
        self.decision_tickets
            .lock()
            .map_err(|_| BUSY)?
            .get(token)
            .filter(|(end, s, ..)| *end > Instant::now() && s == sid)
            .map(|(_, _, t)| t.clone())
            .ok_or(STALE)
    }
}

#[cfg(test)]
#[tokio::test]
async fn agy_p4_t14_listener_guard() {
    use crate::remote::{pairing::DeviceStore, ServerHandle};
    let mut rt = Runtime::new();
    let task = tauri::async_runtime::spawn(std::future::pending::<()>());
    rt.owner = Some(task.inner().id());
    let slot = Mutex::new(Some(ServerHandle::for_tests(task)));
    let store = DeviceStore::memory();
    let run = || {
        rt.accept_in(&slot, &store, &mut false, |_| {
            assert!(slot.try_lock().is_err());
            assert!(rt.acceptance.try_lock().is_err());
            assert!(store.try_with(|_| ()).is_none());
            Ok(Some(42))
        })
    };
    assert_eq!(run().unwrap(), Some(42));
    store.with(|_| assert_eq!(run().unwrap(), None));
    let handle = slot.lock().unwrap().take().unwrap();
    handle.abort();
    assert_eq!(run().unwrap(), None);
}

#[cfg(test)]
#[test]
fn agy_p4_t14_contended_store_releases_fresh() {
    use crate::{
        database::dao::antigravity_control as dao,
        monitor::antigravity::transcript,
        services::antigravity_control::{evidence, receipt, transport},
    };
    let _guard = transport::TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let store = pairing::DeviceStore::memory();
    let rt = Runtime::new();
    let mut target = evidence::fixture_target();
    target.device = dao::device_key("fixture");
    let (scope, view, fingerprint) = transport::binding(&target, "ping", &[], false);
    let row = dao::NewAction {
        device: target.device.clone(),
        device_name: String::new(),
        host: target.host.clone(),
        action: "a".into(),
        session: "s".into(),
        scope,
        view,
        kind: "send".into(),
        fingerprint,
        phase: "reserved".into(),
        created_ms: 1,
    };
    let fresh = store.with(|c| {
        transport::reserve_direct(c, &row, &target)
            .unwrap()
            .unwrap()
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("brain")
        .join(&target.peer.root)
        .join(transcript::LOG);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        "{\"step_index\":0,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"old\"}\n",
    )
    .unwrap();
    let job = transport::LaunchJob {
        target: &target,
        session: "s",
        action: "a",
        body: "ping",
        queue_only: false,
        receipt: receipt::Target {
            dir: dir.path(),
            root: &target.peer.root,
            form: ProcessForm::Cli,
            scope: &row.scope,
            view: &row.view,
        },
    };
    // 仅使用局部无 owner 的运行时，模拟首次接收前设备连接已被占用。
    transport::simulate(
        None,
        &store,
        fresh,
        &job,
        || Ok(true),
        |_| store.with(|_| rt.accept(&store, |_| panic!("busy store entered effect"))),
        || None,
        |_| panic!("unexpected record"),
        || false,
    )
    .unwrap();
    store.with(|c| {
        assert_eq!(
            receipt::readable_phase(c, (&target.device, &target.host, "a")).unwrap(),
            "notSent"
        )
    });
}

impl Listener {
    /// 只在装配阶段等待，等待时不持有监听槽、设备库或接受锁。无提供者也是成功装配。
    pub(crate) async fn start_bound(
        &self,
        state: Arc<RemoteState>,
    ) -> Result<Option<tokio::task::JoinHandle<()>>, ()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.0.current().is_ok() && Instant::now() < deadline {
            let rt = self.0.clone();
            let store = state.store.clone();
            match tokio::task::spawn_blocking(move || rt.try_bind(&store)).await {
                // 只有在临界区首次登记此库的调用负责订阅。重复调用不能关闭原有监听。
                Ok(Ok(BindState::Created)) if self.0.current().is_ok() => {
                    return Ok(self.start(state))
                }
                Ok(Ok(BindState::Existing)) if self.0.current().is_ok() => return Ok(None),
                Ok(Ok(BindState::Busy)) => tokio::time::sleep(Duration::from_millis(10)).await,
                _ => break,
            }
        }
        // 其它并发调用可能已完成绑定；只撤销仍未绑定的启动。
        let _guard = self.0.acceptance.lock().unwrap_or_else(|e| e.into_inner());
        if self.0.store.get().is_none() {
            self.0.open.store(false, Ordering::Release);
            self.0.signal.notify_waiters();
            self.0.wake();
        }
        Err(())
    }
    /// 和 HTTP 监听同代。只有具备原生提供者才需要消费事件。
    pub(crate) fn start(&self, state: Arc<RemoteState>) -> Option<tokio::task::JoinHandle<()>> {
        let bound = self.0.bind_store(&state.store);
        if !bound && self.0.open.load(Ordering::Acquire) {
            return None;
        }
        if bound && self.0.owner.is_some() {
            let mut current = MANAGED.lock().ok()?;
            if self.0.current().is_err() {
                return None;
            }
            *current = Some(Arc::downgrade(&self.0));
        }
        #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
        if bound && self.0.owner.is_some() && matches!(state.store, pairing::DeviceStore::Global) {
            super::pretool::start(&state, &self.0);
        }
        if !dispatch::has_provider(&self.0) {
            return None;
        }
        let rt = self.0.clone();
        let mut events = state.watcher_tx.subscribe();
        let weak = Arc::downgrade(&state);
        Some(tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                if rt.current().is_err() {
                    break;
                }
                let Some(st) = weak.upgrade() else { break };
                let current = rt.clone();
                if tokio::task::spawn_blocking(move || {
                    // 同监听的另一次扫描不能抢占首次接受所需的设备库。
                    // 仅阻塞后台扫描，HTTP、撤权和 close 都不取此锁。
                    let Ok(_sweep) = current.sweep.lock() else {
                        return;
                    };
                    if current.current().is_ok() {
                        dispatch::relay::sweep(&st, &current);
                    }
                })
                .await
                .is_err()
                {
                    rt.close();
                    break;
                }
                #[cfg(test)]
                if let Some(f) = &rt.fixture {
                    f.sweeps.fetch_add(1, Ordering::Release);
                }
                if rt.current().is_err() {
                    break;
                }
                tokio::select! {
                    _=rt.signal.notified()=>(),
                    // 同状态的自然换轮不一定产生 watcher 事件。定时只核对，不提供进度证据。
                    _=tokio::time::sleep(Duration::from_secs(2))=>(),
                    event=events.recv()=>if matches!(event,Err(RecvError::Closed)){rt.close();break}
                }
            }
        }))
    }
}

#[test]
fn agy_p4_t29_poison_is_not_contention() {
    let store = pairing::DeviceStore::memory();
    let rt = Runtime::new();
    let mut missed = false;
    store.with(|_| {
        rt.accept_turn(&store, &mut missed, |_| Ok(Some(())))
            .unwrap();
        assert!(missed);
    });
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store.with(|_| panic!("synthetic poison"));
    }));
    missed = false;
    let _ = rt.accept_turn(&store, &mut missed, |_| -> rusqlite::Result<Option<()>> {
        panic!("must not enter")
    });
    assert!(!missed);
}

#[test]
fn agy_p4_t29_late_close_and_failed_handover() {
    let store = pairing::DeviceStore::memory();
    let old = Runtime::new();
    let next = Runtime::new();
    assert!(old.bind_store(&store));
    store.with(|c| {
        c.execute_batch("CREATE TRIGGER reject_handover BEFORE UPDATE ON agy_listener BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    });
    assert!(!Runtime::new().bind_store(&store));
    store.with(|c| c.execute_batch("DROP TRIGGER reject_handover").unwrap());
    assert!(next.bind_store(&store));
    assert!(old.accept(&store, |_| Ok(Some(()))).unwrap().is_none());
    store.with(|_| old.close());
    assert_eq!(next.accept(&store, |_| Ok(Some(()))).unwrap(), Some(()));
    assert!(!old.bind_store(&store));
    next.close();
}

#[test]
fn agy_p4_t29_external_writer_does_not_block_owner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("owned.sqlite");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.busy_timeout(Duration::from_millis(900)).unwrap();
    ledger::init_control(&c).unwrap();
    ledger::init_outbox(&c).unwrap();
    let second = rusqlite::Connection::open(&path).unwrap();
    second.execute_batch("BEGIN IMMEDIATE").unwrap();
    let begin = Instant::now();
    assert!(ledger::listener_change(&c, 7, true).is_err());
    assert!(begin.elapsed() < Duration::from_millis(250));
    assert_eq!(
        c.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        900
    );
    second.execute_batch("ROLLBACK").unwrap();
    ledger::listener_change(&c, 8, true).unwrap();
    assert!(ledger::owns_listener(&c, 8).unwrap());
}

#[test]
fn agy_p4_t29_r1_external_busy_accept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("owned.sqlite");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.busy_timeout(Duration::from_millis(900)).unwrap();
    ledger::init_control(&c).unwrap();
    let store = pairing::DeviceStore::Owned(Arc::new(Mutex::new(c)));
    let rt = Runtime::new();
    assert!(rt.bind_store(&store));
    let second = rusqlite::Connection::open(&path).unwrap();
    second.execute_batch("BEGIN IMMEDIATE").unwrap();
    let begin = Instant::now();
    let mut missed = false;
    assert!(rt
        .accept_turn(&store, &mut missed, |c| {
            let _tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            Ok(Some(()))
        })
        .is_err());
    assert!(!missed);
    assert!(begin.elapsed() < Duration::from_millis(250));
}
