//! 交付锚只在本进程有效。持久表只能阻止再次交付，不能复原原窗或授写。
use super::*;
use crate::services::opencode_native::{lifecycle::delivery::Witness, NativeHub};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, OnceLock, Weak,
};

#[derive(Clone)]
pub(crate) struct DeliveryRequest {
    pub location: Option<Arc<crate::services::opencode_native::lifecycle::location::Location>>,
    pub device: String,
    /// 仅历史恢复冻结原主机，供同一设备重启监听后找回本机等待。
    pub history_host: Option<String>,
    pub permit: Option<Arc<ReceiptPermit>>,
    pub attempt: Option<String>,
    pub hub: Weak<NativeHub>,
    pub authorized: Arc<dyn Fn() -> bool + Send + Sync>,
    pub authorized_conn: Arc<dyn Fn(&rusqlite::Connection) -> bool + Send + Sync>,
}

impl DeliveryRequest {
    pub(crate) fn owner(&self) -> Option<(String, String)> {
        Some((self.device.clone(), self.attempt.clone()?))
    }
}

pub(super) struct Delivery {
    pub request: DeliveryRequest,
    pub witness: OnceLock<Witness>,
    initial_deadline: OnceLock<std::time::Instant>,
    first_intent: OnceLock<(String, String)>,
    pub baseline: OnceLock<Vec<ObservedWindow>>,
}

impl std::fmt::Debug for Delivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Delivery(<private>)")
    }
}
impl PartialEq for Delivery {
    fn eq(&self, other: &Self) -> bool {
        self.request.device == other.request.device
            && self.request.attempt == other.request.attempt
            && self.request.hub.ptr_eq(&other.request.hub)
    }
}
impl Eq for Delivery {}

impl Delivery {
    pub fn new(request: DeliveryRequest) -> Self {
        Self {
            request,
            witness: OnceLock::new(),
            initial_deadline: OnceLock::new(),
            first_intent: OnceLock::new(),
            baseline: OnceLock::new(),
        }
    }

    pub fn prepare(
        &self,
        hub: &NativeHub,
        sid: &str,
        service: &ServiceDescriptor,
        launch: crate::services::opencode_native::lifecycle::Launch,
        prepared: &crate::inject::resume::PreparedSpawn,
        marker: u128,
    ) -> Result<(), String> {
        let error = || "OC_RUNTIME_UNVERIFIED: original launch could not be anchored".to_owned();
        let argv = prepared.windows_argv.clone().ok_or_else(error)?;
        let mut witness = Witness::new(hub, launch, argv, service, marker).ok_or_else(error)?;
        witness.location = self.request.location.clone();
        let baseline = Witness::baseline(hub, sid)
            .ok_or_else(error)?
            .into_iter()
            .map(|w| ObservedWindow {
                pid: w.pid,
                cmd: String::new(),
                identity: Some(w.identity),
            })
            .collect();
        self.baseline.set(baseline).map_err(|_| error())?;
        self.witness.set(witness).map_err(|_| error())
    }
}

pub(super) fn delivery(pending: &RestorePending) -> Option<&Delivery> {
    pending.created_target.as_ref()?.delivery.as_deref()
}

pub(super) fn observe(
    pending: &RestorePending,
    deadline: std::time::Instant,
) -> Option<ObservedWindow> {
    if std::time::Instant::now() >= deadline {
        return None;
    }
    #[cfg(test)]
    crate::adapter::r3_launch_stage("observe-begin");
    let d = delivery(pending)?;
    if pending.in_flight && d.request.location.is_some() {
        d.initial_deadline.get_or_init(|| deadline);
    }
    if !pending.state.redeemable() || !(d.request.authorized)() {
        return None;
    }
    let hub = d.request.hub.upgrade()?;
    let target = pending.created_target.as_ref()?;
    let service = hub
        .discover_create_service(Path::new(&target.directory.path))
        .ok()?;
    if Some(&service.runtime) != pending.generation.as_ref() || !target.matches(&service) {
        if let Some(pin) = &d.request.location {
            pin.reject();
        }
        return None;
    }
    #[cfg(test)]
    crate::adapter::r3_launch_stage("service-current");
    let proof = d.witness.get()?.observe_on_worker(
        &hub,
        &service,
        &target.directory,
        &pending.session_id,
        deadline,
        d.request.authorized.as_ref(),
    )?;
    (d.request.authorized)().then_some(ObservedWindow {
        pid: proof.window.pid,
        cmd: String::new(),
        identity: Some(proof.key),
    })
}

fn receipt(sid: &str, device: &str, attempt: &str) -> Option<RestorePending> {
    RESTORE_RECEIPTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|r| r.device == device && r.attempt == attempt && r.pending.session_id == sid)
        .map(|r| r.pending.clone())
}

/// 继续创建只能核对这一次实际交付的原锚。查找时不占用设备库或持有收据锁做 I/O。
pub(crate) fn original_create_location(
    hub: &Arc<NativeHub>,
    device: &str,
    record: &crate::database::dao::opencode_creates::CreateRecord,
) -> Option<Arc<crate::services::opencode_native::lifecycle::location::Location>> {
    let sid = record.session_id.as_deref()?;
    let original = receipt(sid, device, &format!("create:{}", record.request_id))?;
    let d = delivery(&original)?;
    if !d.request.hub.ptr_eq(&Arc::downgrade(hub)) {
        return None;
    }
    d.request.location.clone()
}

pub(crate) enum CreationReadError {
    Busy,
    Query,
}

/// 队列首次冻结回读只能绑定原首句，不能由后续新的会话快照覆盖明确冲突。
pub(crate) fn queued_creation_location(
    hub: &NativeHub,
    row: &crate::database::dao::opencode_actions::ActionRow,
) -> Result<
    Option<Arc<crate::services::opencode_native::lifecycle::location::Location>>,
    CreationReadError,
> {
    let record = hub
        .store()
        .try_with(|conn| {
            crate::database::dao::opencode_creates::first_sentence_target(
                conn,
                &row.device_id,
                &row.action_id,
            )
        })
        .ok_or(CreationReadError::Busy)?
        .map_err(|_| CreationReadError::Query)?;
    Ok(record.and_then(|record| original_first_location(hub, row, &record)))
}

fn original_first_location(
    hub: &NativeHub,
    row: &crate::database::dao::opencode_actions::ActionRow,
    record: &crate::database::dao::opencode_creates::CreateRecord,
) -> Option<Arc<crate::services::opencode_native::lifecycle::location::Location>> {
    let pending = receipt(
        &row.session_id,
        &row.device_id,
        &format!("create:{}", record.request_id),
    )?;
    let d = delivery(&pending)?;
    if !std::ptr::eq(d.request.hub.upgrade()?.as_ref(), hub)
        || !pending.state.redeemable()
        || !(d.request.authorized)()
        || d.first_intent.get()?.0 != row.action_id
        || record.session_id.as_deref() != Some(&row.session_id)
        || record.confirmed_window_identity.is_none()
        || record.confirmed_window_identity != pending.settled_window_identity
        || !matches!(
            d.witness.get()?.first_launch(record)?,
            FirstLaunch::Managed(_)
        )
    {
        return None;
    }
    d.request.location.clone()
}

/// 当前监听已复核配对和权限。原监听失效不妨碍原设备结束等待，窗口确认仍要原授权。
pub(crate) fn recoverable_history_attempt(sid: &str, device: &str, host: &str) -> Option<String> {
    let entries = PENDINGS.lock().ok()?;
    let pending = entries.get(sid)?;
    let request = &delivery(pending)?.request;
    let (owner, attempt) = request.owner()?;
    if owner != device
        || attempt.len() != 32
        || request.history_host.as_deref() != Some(host.trim())
    {
        return None;
    }
    (receipt(sid, device, &attempt)?.request_token == pending.request_token).then_some(attempt)
}

pub(crate) fn history_status(sid: &str, device: &str, attempt: &str) -> Option<Option<String>> {
    let pending = receipt(sid, device, attempt)?;
    let confirmed = pending.settled_window_identity.as_ref().and_then(|key| {
        let d = delivery(&pending)?;
        if !pending.state.redeemable() || d.witness.get().is_none() || !(d.request.authorized)() {
            return None;
        }
        let current = pick_new_window(observer_for(sid)(&pending), &pending.baseline)?.identity?;
        if !(d.request.authorized)() {
            return None;
        }
        (current == *key).then_some(current)
    });
    Some(confirmed)
}

/// 预留数量和收据表共享同一把锁。Drop 只单向减计数，绝不反向再取收据锁。
static RESERVED: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct ReceiptPermit(AtomicBool);

impl ReceiptPermit {
    pub(crate) fn reserve() -> Option<Arc<Self>> {
        let mut receipts = RESTORE_RECEIPTS.lock().unwrap_or_else(|e| e.into_inner());
        if !make_room(&mut receipts) {
            return None;
        }
        RESERVED.fetch_add(1, Ordering::AcqRel);
        Some(Arc::new(Self(AtomicBool::new(true))))
    }

    fn release(&self) -> bool {
        if self.0.swap(false, Ordering::AcqRel) {
            RESERVED.fetch_sub(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    }
}

impl Drop for ReceiptPermit {
    fn drop(&mut self) {
        self.release();
    }
}

/// 只回收已经结算、没有用户或任务正在消费的旧收据。持久行按原请求继续防重。
fn make_room(receipts: &mut Vec<RestoreReceipt>) -> bool {
    if receipts.len() + RESERVED.load(Ordering::Acquire) < 1024 {
        return true;
    }
    let Some(index) = receipts.iter().position(|r| {
        r.pending.settled_window_identity.is_some()
            && r.pending
                .created_target
                .as_ref()
                .and_then(|t| t.delivery.as_ref())
                .is_some_and(|d| {
                    Arc::strong_count(d) == 1
                        && d.request
                            .permit
                            .as_ref()
                            .is_none_or(|permit| Arc::strong_count(permit) == 1)
                })
    }) else {
        return false;
    };
    receipts.remove(index);
    true
}

/// 在原表锁内把创建阶段的预留名额换成真实收据，历史请求也必须为预留者让出名额。
pub(super) fn admit(receipts: &mut Vec<RestoreReceipt>, pending: &RestorePending) -> bool {
    match delivery(pending).and_then(|d| d.request.permit.as_ref()) {
        Some(permit) => permit.release(),
        None => make_room(receipts),
    }
}

/// 放弃期间仍由原 token 占有起窗权。释放注册表锁后再核权并写持久行，
/// 迟到观察在最终 CAS 处会看到 in_flight，不能抢先删掉占位。
pub(crate) fn abandon_history(
    sid: &str,
    device: &str,
    attempt: &str,
    commit: impl FnOnce() -> bool,
) -> bool {
    let token = {
        let mut entries = PENDINGS.lock().unwrap_or_else(|e| e.into_inner());
        match (entries.get_mut(sid), receipt(sid, device, attempt)) {
            (Some(pending), Some(owned)) if pending.request_token == owned.request_token => {
                if pending.in_flight {
                    return false;
                }
                pending.in_flight = true;
                Some(pending.request_token.clone())
            }
            _ => None,
        }
    };
    let committed = commit();
    let removed = {
        let mut entries = PENDINGS.lock().unwrap_or_else(|e| e.into_inner());
        let ours = entries
            .get_mut(sid)
            .filter(|p| Some(&p.request_token) == token.as_ref());
        if !committed {
            if let Some(p) = ours {
                p.in_flight = false;
            }
            return false;
        }
        let removed = if ours.is_some() {
            entries.remove(sid)
        } else {
            None
        };
        RESTORE_RECEIPTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r| {
                r.device != device
                    || r.attempt != attempt
                    || r.pending.session_id != sid
                    || token
                        .as_ref()
                        .is_some_and(|token| token != &r.pending.request_token)
            });
        removed
    };
    if let Some(p) = removed {
        settle_env_secret_file(&p.env_secret_path);
    }
    true
}

pub(super) enum ReceiptCheck {
    Initial,
    Recheck,
    Settled,
}

pub(super) fn created_receipt(
    session: &Session,
    request: &DeliveryRequest,
    service: &ServiceDescriptor,
    directory: &CreateDirectory,
    check: ReceiptCheck,
) -> Option<Confirmed> {
    let original = receipt(&session.id, &request.device, request.attempt.as_deref()?)?;
    if !(request.authorized)()
        || original.generation.as_ref() != Some(&service.runtime)
        || original
            .created_target
            .as_ref()
            .is_none_or(|t| t.directory != *directory || !t.matches(service))
        || !delivery(&original)?.request.hub.ptr_eq(&request.hub)
    {
        return None;
    }
    let key = if let Some(frozen) = &original.settled_window_identity {
        let d = delivery(&original)?;
        let deadline = if matches!(check, ReceiptCheck::Initial) && d.request.location.is_some() {
            *d.initial_deadline.get()?
        } else {
            std::time::Instant::now() + observe_budget()
        };
        let checked = observe(&original, deadline)?.identity?;
        if checked != *frozen {
            return None;
        }
        checked
    } else {
        if !matches!(check, ReceiptCheck::Recheck) {
            return None;
        }
        let deadline = std::time::Instant::now() + observe_budget();
        let pending = PENDINGS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session.id)
            .filter(|p| {
                p.request_token == original.request_token && !p.in_flight && p.state.redeemable()
            })
            .cloned()?;
        let candidate = pick_new_window(
            observe_until(&pending, &production_restore_observer, deadline),
            &pending.baseline,
        )?;
        if !(request.authorized)()
            || !redeem_confirmed_pending(&PENDINGS, &pending, &candidate, deadline)
        {
            return None;
        }
        settle_env_secret_file(&pending.env_secret_path);
        candidate.identity?
    };
    let frozen = delivery(&original)?.witness.get()?.frozen()?;
    (frozen.key == key && (request.authorized)()).then_some(frozen)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FirstLaunch {
    Managed(u64),
    Explicit,
}

// 只有原创建处理器在同步首次交付后可登记。它随收据失效，不能由重启或客户端重造。
pub(crate) fn arm_first_sentence(
    hub: &NativeHub,
    device: &str,
    record: &crate::database::dao::opencode_creates::CreateRecord,
) -> Option<FirstLaunch> {
    let command = record.first_command(String::new())?;
    let pending = receipt(
        &command.session_id,
        device,
        &format!("create:{}", record.request_id),
    )?;
    let d = delivery(&pending)?;
    let owner = d.request.hub.upgrade()?;
    if !std::ptr::eq(owner.as_ref(), hub)
        || !(d.request.authorized)()
        || !record.creation_verified
        || record.expected_session_id() != record.session_id
        || pending.settled_window_identity != record.confirmed_window_identity
        || pending.settled_window_identity.is_none()
    {
        return None;
    }
    let launch = d.witness.get()?.first_launch(record)?;
    d.first_intent
        .set((
            command.action_id.clone(),
            crate::services::opencode_native::actions::payload_sha256(&command),
        ))
        .ok()?;
    Some(launch)
}

// 持有原收据的 Arc，避免长耗时复核期间被容量回收。设备事务内不做发现、读镜像或抢收据锁。
pub(crate) struct FirstSentenceProof {
    launch: FirstLaunch,
    delivery: Arc<Delivery>,
    window: Confirmed,
    project: CreateDirectory,
    program_pin: [u8; 32],
    launch_pin: [u8; 32],
}

pub(crate) fn first_sentence_proof(
    hub: &NativeHub,
    device: &str,
    action: &str,
    service: &ServiceDescriptor,
) -> Option<FirstSentenceProof> {
    let record = hub
        .store()
        .with(|conn| {
            crate::database::dao::opencode_creates::first_sentence_target(conn, device, action)
        })
        .ok()??;
    let sid = record.session_id.as_deref()?;
    let pending = receipt(sid, device, &format!("create:{}", record.request_id))?;
    let d = pending.created_target.as_ref()?.delivery.clone()?;
    let owner = d.request.hub.upgrade()?;
    let witness = d.witness.get()?;
    if !std::ptr::eq(owner.as_ref(), hub)
        || !pending.state.redeemable()
        || !record.matches_service(service)
        || !(d.request.authorized)()
        || d.first_intent.get()?.0 != action
    {
        return None;
    }
    let window = witness.observe(hub, service, &record.project, sid)?;
    if pending.settled_window_identity.as_deref() != Some(&window.key) {
        return None;
    }
    Some(FirstSentenceProof {
        launch: witness.first_launch(&record)?,
        delivery: d,
        window,
        project: record.project,
        program_pin: record.program_pin?,
        launch_pin: record.launch_pin?,
    })
}

impl FirstSentenceProof {
    pub(crate) fn check_creation(
        &self,
        observation: &crate::services::opencode_native::lifecycle::location::CreationObservation,
    ) -> bool {
        matches!(self.launch, FirstLaunch::Managed(_))
            && self
                .delivery
                .request
                .location
                .as_ref()
                .is_some_and(|pin| observation.bind(pin))
    }

    pub(crate) fn check(
        &self,
        conn: &rusqlite::Connection,
        device: &str,
        action: &str,
        fingerprint: &str,
        expected: &crate::database::dao::opencode_actions::ExpectedWindowsWindow,
        service: &ServiceDescriptor,
    ) -> Option<()> {
        let window = &self.window;
        let creation = u64::try_from(expected.service_creation).ok()?;
        if self.delivery.request.location.as_ref().is_some_and(|pin| {
            !pin.matches_scope(
                &expected.key.session_id,
                &expected.location,
                &expected.project_id,
                creation,
            )
        }) || self.launch != FirstLaunch::Managed(creation)
            || !expected.is_complete()
            || service.explicit
            || window.key != expected.key.window_identity
            || expected.key.session_id != expected.target.session_id
            || expected.key.window_pid != i64::from(window.window.pid)
            || Some(&expected.key.window_boot) != window.window.boot.as_ref()
            || crate::monitor::opencode_observation::windows_window_key(
                &window.window,
                u64::try_from(expected.key.window_creation).ok()?,
            ) != window.key
        {
            return None;
        }
        self.check_original(conn, device, action, fingerprint, &expected.target, service)
    }

    pub(crate) fn check_explicit(
        &self,
        conn: &rusqlite::Connection,
        device: &str,
        action: &str,
        fingerprint: &str,
        target: &crate::services::opencode_native::types::NativeTarget,
        source: (
            &ServiceDescriptor,
            &crate::services::opencode_native::binding_gate::LockedWindow,
        ),
    ) -> Option<()> {
        let (service, window) = source;
        if self.launch != FirstLaunch::Explicit || self.window.window != *window {
            return None;
        }
        let pin = crate::database::dao::opencode_pinned_windows::pinned_window_conn(
            conn,
            &target.session_id,
        )
        .ok()??;
        if pin.window_pid != i64::from(window.pid)
            || pin.window_started_at_ms != window.started_at_ms
            || pin.window_boot != window.boot
            || pin.service_id != target.runtime.service_id
            || pin.runtime_pid != i64::from(target.runtime.pid)
            || pin.runtime_started_at_ms != target.runtime.started_at_ms
            || Path::new(&pin.directory) != target.directory
        {
            return None;
        }
        self.check_original(conn, device, action, fingerprint, target, service)
    }

    fn check_original(
        &self,
        conn: &rusqlite::Connection,
        device: &str,
        action: &str,
        fingerprint: &str,
        target: &crate::services::opencode_native::types::NativeTarget,
        service: &ServiceDescriptor,
    ) -> Option<()> {
        let record =
            crate::database::dao::opencode_creates::first_sentence_target(conn, device, action)
                .ok()??;
        let d = &self.delivery;
        let (original, digest) = d.first_intent.get()?;
        if d.request.device != device
            || d.request.attempt.as_deref() != Some(&format!("create:{}", record.request_id))
            || original != action
            || digest != fingerprint
            || !(d.request.authorized_conn)(conn)
            || !record.creation_verified
            || record.expected_session_id() != record.session_id
            || record.confirmed_window_identity.as_deref() != Some(&self.window.key)
            || !record.matches_bound_window(target, &self.window.window)
            || !record.matches_service(service)
            || record.project != self.project
            || record.program_pin != Some(self.program_pin)
            || record.launch_pin != Some(self.launch_pin)
            || crate::services::opencode_native::actions::payload_sha256(
                &record.first_command(String::new())?,
            ) != fingerprint
        {
            return None;
        }
        Some(())
    }
}

#[cfg(test)]
pub(crate) fn seed_queue_delivery(
    hub: &Arc<NativeHub>,
    service: &ServiceDescriptor,
    device: &str,
    record: &mut crate::database::dao::opencode_creates::CreateRecord,
    active: Arc<AtomicBool>,
    on_observe: Arc<dyn Fn(&NativeHub) + Send + Sync>,
) -> impl Drop {
    use crate::database::dao::opencode_creates;
    let sid = record.session_id.clone().unwrap();
    let window = record.confirmed_window.clone().unwrap();
    let witness = crate::services::opencode_native::lifecycle::delivery::queue_delivery_fixture(
        hub, service, record, window, on_observe,
    );
    let directory = &record.project;
    let confirmed = witness.observe(hub, service, directory, &sid).unwrap();
    let attempt = format!("create:{}", record.request_id);
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            PENDINGS
                .lock()
                .unwrap()
                .retain(|_, p| p.request_token != self.0);
            RESTORE_RECEIPTS
                .lock()
                .unwrap()
                .retain(|r| r.attempt != self.0);
        }
    }
    let cleanup = Cleanup(attempt.clone());
    let auth = active.clone();
    let owner = device.to_owned();
    let delivery = Arc::new(Delivery::new(DeliveryRequest {
        history_host: None,
        location: witness.location.clone(),
        device: device.into(),
        attempt: Some(attempt.clone()),
        permit: None,
        hub: Arc::downgrade(hub),
        authorized: Arc::new(move || auth.load(Ordering::SeqCst)),
        authorized_conn: Arc::new(move |conn| {
            active.load(Ordering::SeqCst)
                && crate::remote::pairing::device_valid(
                    conn,
                    &owner,
                    chrono::Utc::now().timestamp_millis(),
                )
        }),
    }));
    assert!(delivery.witness.set(witness).is_ok());
    let target = CreatedRestoreTarget {
        delivery: Some(delivery),
        directory: directory.clone(),
        endpoint: service.endpoint.clone(),
        version: service.version.clone(),
        credential_hash: Sha256::digest(service.password.as_bytes()).into(),
    };
    let settled = record.window == opencode_creates::CreateWindow::Opened;
    let receipt = RestoreReceipt {
        device: device.into(),
        attempt: attempt.clone(),
        late_observation_started: false,
        pending: RestorePending {
            session_id: sid.clone(),
            effect_sig: String::new(),
            state_file: None,
            expected_directory: Some(directory.path.clone().into()),
            created_at_ms: 0,
            env_secret_path: None,
            generation: Some(service.runtime.clone()),
            created_target: Some(target),
            settled_window_identity: settled.then(|| confirmed.key.clone()),
            state: RestorePendingState::Delivered,
            request_token: attempt,
            baseline: vec![],
            in_flight: false,
        },
    };
    if !settled {
        assert!(PENDINGS
            .lock()
            .unwrap()
            .insert(sid.clone(), receipt.pending.clone())
            .is_none());
        record.confirmed_window = None;
    }
    RESTORE_RECEIPTS.lock().unwrap().push(receipt);
    record.confirmed_window_identity = settled.then_some(confirmed.key);
    record.creation_verified = true;
    hub.store()
        .with(|conn| assert!(opencode_creates::reserve(conn, device, record).unwrap()));
    if record.first_sentence.is_some() {
        assert_eq!(
            arm_first_sentence(hub, device, record),
            Some(if service.version == "2.6.6" {
                FirstLaunch::Managed(
                    crate::services::opencode_native::process_creation(service.runtime.pid)
                        .unwrap(),
                )
            } else {
                FirstLaunch::Explicit
            })
        );
    }
    cleanup
}

#[cfg(all(test, target_arch = "aarch64"))]
pub(crate) fn exercise_first_guard(
    hub: &Arc<NativeHub>,
    service: &ServiceDescriptor,
    directory: &CreateDirectory,
    launch: &crate::services::opencode_native::lifecycle::Launch,
    witness_for: impl FnOnce(&str, Arc<AtomicBool>) -> Witness,
) {
    use crate::database::dao::{
        opencode_actions::ExpectedWindowsWindow,
        opencode_creates::{self, CreateRecord, CreateWindow},
        opencode_windows_window_routes::RouteKey,
    };
    use crate::services::opencode_native::{actions::payload_sha256, types::NativeTarget};
    let device = "fixture-first";
    let mut record = CreateRecord::new(
        device,
        "f".repeat(32),
        directory.clone(),
        service,
        Some("首句".into()),
    );
    let sid = record.expected_session_id().unwrap();
    let attempt = format!("create:{}", record.request_id);
    let competing = Arc::new(AtomicBool::new(false));
    let witness = witness_for(&sid, competing.clone());
    let confirmed = witness.observe(hub, service, directory, &sid).unwrap();
    let authorized = Arc::new(AtomicBool::new(true));
    let auth = authorized.clone();
    let delivery = Arc::new(Delivery::new(DeliveryRequest {
        history_host: None,
        location: None,
        device: device.into(),
        attempt: Some(attempt.clone()),
        permit: None,
        hub: Arc::downgrade(hub),
        authorized: Arc::new(|| true),
        authorized_conn: Arc::new(move |_| auth.load(Ordering::SeqCst)),
    }));
    assert!(delivery.witness.set(witness).is_ok());
    let target = CreatedRestoreTarget {
        delivery: Some(delivery),
        directory: directory.clone(),
        endpoint: service.endpoint.clone(),
        version: service.version.clone(),
        credential_hash: Sha256::digest(service.password.as_bytes()).into(),
    };
    RESTORE_RECEIPTS.lock().unwrap().push(RestoreReceipt {
        device: device.into(),
        attempt,
        late_observation_started: false,
        pending: RestorePending {
            session_id: sid.clone(),
            effect_sig: String::new(),
            state_file: None,
            expected_directory: Some(directory.path.clone().into()),
            created_at_ms: 0,
            env_secret_path: None,
            generation: Some(service.runtime.clone()),
            created_target: Some(target),
            settled_window_identity: Some(confirmed.key.clone()),
            state: RestorePendingState::Delivered,
            request_token: "first".into(),
            baseline: vec![],
            in_flight: false,
        },
    });
    record.session_id = Some(sid.clone());
    record.window = CreateWindow::Opened;
    record.creation_verified = true;
    record.window_attempted = true;
    record.confirmed_window = Some(confirmed.window.clone());
    record.confirmed_window_identity = Some(confirmed.key.clone());
    record.launch_pin = Some(launch.pin());
    record.program_pin = Some(launch.program_pin());
    hub.store()
        .with(|conn| assert!(opencode_creates::reserve(conn, device, &record).unwrap()));
    let action = &record.first_action_id;
    let fingerprint = payload_sha256(&record.first_command("local".into()).unwrap());
    assert!(first_sentence_proof(hub, device, action, service).is_none());
    assert!(matches!(
        arm_first_sentence(hub, device, &record),
        Some(FirstLaunch::Managed(_))
    ));
    assert!(arm_first_sentence(hub, device, &record).is_none());
    let proof = first_sentence_proof(hub, device, action, service).unwrap();
    let mut expected = ExpectedWindowsWindow {
        key: RouteKey {
            session_id: sid.clone(),
            window_identity: confirmed.key,
            window_pid: 151,
            window_creation: 2_000_023,
            window_boot: "first".into(),
        },
        route_version: 1,
        target: NativeTarget {
            runtime: service.runtime.clone(),
            session_id: sid,
            directory: directory.path.clone().into(),
        },
        service_creation: i64::try_from(proof.delivery.witness.get().unwrap().service_creation())
            .unwrap(),
        address: service.endpoint.to_string(),
        location: directory.path.clone(),
        project_id: "fixture".into(),
    };
    let accepts = |e: &ExpectedWindowsWindow, d: &str, id: &str, hash: &str| {
        hub.store()
            .with(|conn| proof.check(conn, d, id, hash, e, service).is_some())
    };
    assert!(accepts(&expected, device, action, &fingerprint));
    assert!(!accepts(&expected, "other", action, &fingerprint));
    assert!(!accepts(
        &expected,
        device,
        "act_create_other",
        &fingerprint
    ));
    assert!(!accepts(&expected, device, action, "different text"));
    expected.service_creation += 1;
    assert!(!accepts(&expected, device, action, &fingerprint));
    expected.service_creation -= 1;
    expected.key.window_creation += 1;
    assert!(!accepts(&expected, device, action, &fingerprint));
    expected.key.window_creation -= 1;
    expected.target.runtime.started_at_ms += 1;
    assert!(!accepts(&expected, device, action, &fingerprint));
    expected.target.runtime.started_at_ms -= 1;
    authorized.store(false, Ordering::SeqCst);
    assert!(!accepts(&expected, device, action, &fingerprint));
    authorized.store(true, Ordering::SeqCst);
    competing.store(true, Ordering::SeqCst);
    assert!(first_sentence_proof(hub, device, action, service).is_none());
    competing.store(false, Ordering::SeqCst);
    assert!(first_sentence_proof(hub, device, action, service).is_some());
    RESTORE_RECEIPTS
        .lock()
        .unwrap()
        .retain(|r| r.device != device);
    assert!(first_sentence_proof(hub, device, action, service).is_none());
}
