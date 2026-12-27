//! 仅在原生条件提交端内创建交互客户端。首句对本机进程参数读取者可见。
//! 当前无正式资格，不得用启动后的观察补足原子性或传递敏感内容。
#[cfg(test)]
use super::evidence::Observation;
#[cfg(any(target_os = "macos", windows))]
use super::peer::ConfigRoot;
use super::{
    evidence::{self, Target},
    receipt::{self, Outcome},
    Operation,
};
#[cfg(any(target_os = "macos", windows))]
use crate::{adapter::antigravity::launch, monitor::hook_listener::view};
use crate::{monitor::hook_listener::session_id_allowed, services::antigravity_quota::VerifiedCli};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", windows))]
mod supervisor;
#[cfg(any(target_os = "macos", windows))]
pub use supervisor::dispatch_supervisor;
#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
pub use supervisor::shadow_owner;
#[cfg(any(target_os = "macos", windows))]
pub(crate) use supervisor::{prepare_supervisor, recovery_gate, restore_observer};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::working_set_for;
mod transition;
#[cfg(any(windows, test))]
#[path = "transport/windows/argv.rs"]
mod windows_argv;
pub(crate) use transition::{begin_tool_change, tool_changing};

#[cfg(target_os = "macos")]
type PlatformClient = macos::Client;
#[cfg(windows)]
type PlatformClient = windows::Client;

/// 串行化「最终授权/目标复核 + 创建临时客户端」与撤权：撤权先取此锁，再清票据/回收。
pub(crate) static LAUNCH_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
thread_local! {
    static LAUNCH_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// 可重入启动门：同一线程内（如复核触发清票）不重复加锁，跨线程仍严格串行。
pub(crate) struct LaunchGate(
    Option<std::sync::MutexGuard<'static, ()>>,
    #[cfg(any(target_os = "macos", windows))] Option<supervisor::Guard>,
);
pub(crate) fn lock_launch_gate() -> LaunchGate {
    let reentrant = LAUNCH_DEPTH.with(|d| d.get() > 0);
    let guard = if reentrant {
        None
    } else {
        Some(LAUNCH_GATE.lock().unwrap_or_else(|e| e.into_inner()))
    };
    LAUNCH_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    LaunchGate(
        guard,
        #[cfg(any(target_os = "macos", windows))]
        if reentrant { None } else { supervisor::enter() },
    )
}
impl Drop for LaunchGate {
    fn drop(&mut self) {
        LAUNCH_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        #[cfg(any(target_os = "macos", windows))]
        drop(self.1.take());
        drop(self.0.take());
    }
}

#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn cli_args(root: &str, body: &str) -> Option<Vec<String>> {
    if !session_id_allowed(root)
        || root.starts_with('-')
        || body.trim().is_empty()
        || body.contains('\0')
    {
        return None;
    }
    Some(vec![
        "--server".into(),
        "--conversation".into(),
        root.into(),
        format!("--prompt-interactive={body}"),
    ])
}

/// Windows CreateProcessW 逐参数标准引号/反斜杠转义后的 UTF-16 单元数（含分隔空格与末尾 NUL）。
/// 仅做纯边界计算，不读取环境、不启动进程。
#[cfg(test)]
pub(crate) fn windows_command_line_units(
    program: &std::path::Path,
    args: &[String],
) -> Option<usize> {
    windows_argv::encode(program, args).map(|units| units.len())
}

#[cfg(test)]
pub(crate) fn windows_argv_within_limit(program: &std::path::Path, args: &[String]) -> bool {
    windows_command_line_units(program, args).is_some_and(|units| units <= 32767)
}

// 同一桌面主机进程跨监听代际共用，直到回收线程释放登记才归还。
static BUSY: AtomicBool = AtomicBool::new(false);
#[cfg(all(test, any(target_os = "macos", windows)))]
static REAP_COUNTS: std::sync::Mutex<[usize; 3]> = std::sync::Mutex::new([0; 3]);

#[derive(Clone, Copy, PartialEq)]
struct ProcessKey {
    pid: u32,
    born: u64,
}
fn may_reap(owned: Option<ProcessKey>, current: ProcessKey, primary: bool) -> bool {
    !primary && owned == Some(current)
}

// 每次认领分配独立停止句柄，超时仍由持有 Child 的线程负责，不能归还许可。
#[derive(Default)]
struct Recovery {
    gate: Option<std::sync::Arc<std::fs::File>>,
    control: Option<std::process::ChildStdin>,
    session: Option<String>,
    listener: Option<u64>,
    device: Option<String>,
    root_key: Option<String>,
    stop: Option<mpsc::Sender<()>>,
    cancelled: bool,
    done: bool,
}
type RecoverySlot = std::sync::Arc<(std::sync::Mutex<Recovery>, std::sync::Condvar)>;
static ACTIVE: std::sync::Mutex<Option<RecoverySlot>> = std::sync::Mutex::new(None);

/// 失去等待归属（ECHILD 等）的临时客户端：保留 Permit 与登记，直到精确出生核实原进程已消失。
struct Orphaned {
    _permit: Permit,
    _registration: Option<crate::adapter::antigravity::launch::DeliveryGuard>,
    pid: u32,
    born: u64,
}
static ORPHANED: std::sync::Mutex<Vec<Orphaned>> = std::sync::Mutex::new(Vec::new());
static ORPHAN_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn exact_generation_gone(pid: u32, born: u64) -> bool {
    if born == 0 {
        return false;
    }
    match view::process(pid) {
        Some(p) => p.born != born,
        None => false,
    }
}

fn reap_orphans_with(mut gone: impl FnMut(u32, u64) -> bool) -> usize {
    let Ok(mut q) = ORPHANED.lock() else {
        return 0;
    };
    let before = q.len();
    q.retain(|o| !gone(o.pid, o.born));
    before - q.len()
}

fn ensure_orphan_checker() {
    if ORPHAN_STARTED.load(Ordering::Acquire) {
        return;
    }
    if std::thread::Builder::new()
        .name("tuvis-agy-orphan".into())
        .spawn(|| loop {
            let n = reap_orphans_with(exact_generation_gone);
            if n > 0 {
                log::warn!(
                    "Antigravity 失去等待归属的临时客户端经精确出生核实已消失，释放 {n} 项资源"
                );
            }
            std::thread::sleep(Duration::from_millis(250));
        })
        .is_ok()
    {
        ORPHAN_STARTED.store(true, Ordering::Release);
    }
}

/// 失去等待归属时调用：绝不立即归还 Permit / 登记；后台仅以精确出生确认原进程消失后才释放。
pub(crate) fn park_lost_ownership(
    permit: Permit,
    registration: Option<crate::adapter::antigravity::launch::DeliveryGuard>,
    pid: u32,
    born: u64,
) {
    if let Ok(mut q) = ORPHANED.lock() {
        q.push(Orphaned {
            _permit: permit,
            _registration: registration,
            pid,
            born,
        });
    } else {
        // 极端情况下锁中毒：宁可保留占用也不能提前归还许可。
        std::mem::forget(permit);
        std::mem::forget(registration);
        return;
    }
    ensure_orphan_checker();
}

#[cfg(test)]
pub(crate) fn park_lost_ownership_deferred_for_test(permit: Permit, pid: u32, born: u64) {
    ORPHANED.lock().unwrap().push(Orphaned {
        _permit: permit,
        _registration: None,
        pid,
        born,
    });
}

#[cfg(test)]
pub(crate) fn reap_orphans_for_test(gone: impl FnMut(u32, u64) -> bool) -> usize {
    reap_orphans_with(gone)
}

pub(crate) fn orphaned_count() -> usize {
    ORPHANED.lock().map(|q| q.len()).unwrap_or(0)
}

/// 是否仍有属于该设备账本身份的临时客户端占用独占许可（WP3：资源未归还时 /view 不得报 ready）。
/// 按设备作用域核对恢复槽：许可尚未登记设备或登记为本设备时视为占用；他设备占用不阻断本视图。
#[cfg(any(
    test,
    all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")
))]
pub(crate) fn permit_busy_for(device_key: &str) -> bool {
    match ACTIVE.lock() {
        Ok(slot) => slot.as_ref().is_some_and(|s| {
            let recovery = s.0.lock();
            match recovery {
                Ok(r) => !r.done && r.device.as_deref().is_none_or(|d| d == device_key),
                Err(_) => true,
            }
        }),
        Err(_) => BUSY.load(Ordering::Acquire),
    }
}

/// 同根等待视图的资源闸：其他设备在同一原会话根的临时客户端未确认退出时也阻断直发签票。
/// 未标记根键的在途许可（旧夹具/初始化前）保守视为占用任何根。
pub(crate) fn permit_busy_for_root(root_key: &str) -> bool {
    match ACTIVE.lock() {
        Ok(slot) => slot.as_ref().is_some_and(|s| {
            let recovery = s.0.lock();
            match recovery {
                Ok(r) => !r.done && r.root_key.as_deref().is_none_or(|k| k == root_key),
                Err(_) => true,
            }
        }),
        Err(_) => BUSY.load(Ordering::Acquire),
    }
}

/// 持启动门调用，撤销尚未消费的一次性交接；普通读取不得触及该通道。
pub(crate) fn invalidate_pending(session: Option<&str>) {
    invalidate_matching(session, None)
}
pub(crate) fn invalidate_device_pending(device: &str) {
    invalidate_matching(None, Some(device))
}
fn invalidate_matching(session: Option<&str>, device: Option<&str>) {
    if let Some(slot) = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let mut active = slot.0.lock().unwrap_or_else(|e| e.into_inner());
        if active.gate.is_some()
            && active.stop.is_none()
            && session.is_none_or(|s| active.session.as_deref() == Some(s))
            && device.is_none_or(|d| active.device.as_deref() == Some(d))
        {
            active.control.take();
            active.cancelled = true;
        }
    }
}

pub(crate) fn cancel_client(device: Option<&str>, budget: Duration) -> bool {
    cancel_owned(None, device, budget)
}

pub(crate) fn cancel_owned(epoch: Option<u64>, device: Option<&str>, budget: Duration) -> bool {
    stop_owned(epoch, device).is_none_or(|pending| pending.wait(budget))
}

pub(crate) struct PendingRecovery(RecoverySlot);
impl PendingRecovery {
    pub(crate) fn wait(self, budget: Duration) -> bool {
        let slot = self.0;
        let active = slot.0.lock().unwrap_or_else(|e| e.into_inner());
        let (active, _) = slot
            .1
            .wait_timeout_while(active, budget, |a| !a.done)
            .unwrap_or_else(|e| e.into_inner());
        active.done
    }
}

/// 同步捕获当时那一项并发出通知。后台只等待已捕获的句柄，不再查看新一代槽。
pub(crate) fn stop_owned(epoch: Option<u64>, device: Option<&str>) -> Option<PendingRecovery> {
    let slot = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let mut active = slot.0.lock().unwrap_or_else(|e| e.into_inner());
    if epoch.is_some() && active.listener != epoch {
        return None;
    }
    if device.is_some() && active.device.as_deref() != device {
        return None;
    }
    active.cancelled = true;
    active.control.take();
    if let Some(stop) = &active.stop {
        let _ = stop.send(());
    }
    drop(active);
    Some(PendingRecovery(slot))
}

pub(crate) struct Permit {
    recovery: RecoverySlot,
}
impl Permit {
    pub(crate) fn take() -> Option<Self> {
        let mut slot = ACTIVE.lock().ok()?;
        BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        let recovery = RecoverySlot::default();
        *slot = Some(recovery.clone());
        Some(Self { recovery })
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        let mut slot = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        self.recovery
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .done = true;
        *slot = None;
        BUSY.store(false, Ordering::Release);
        self.recovery.1.notify_all();
    }
}

/// 临时客户端资源结论：只有原始子进程句柄确认退出才算回收（PTY EOF/ECHILD/close 返回均不算）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ClientReclaim {
    NaturalExit(std::time::Instant),
    Terminated(std::time::Instant),
    ExitObserved(std::time::Instant),
    Pending,
}

#[must_use]
pub(crate) struct DeliveryGuard {
    pub(crate) capture: Option<super::metrics::Capture>,
    independent: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    owner: Option<String>,
    #[cfg(test)]
    pid: u32,
    #[allow(dead_code)] // 仅测试读取（回收断言），生产路径以 pid/started_at 为准
    born: u64,
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
    /// 单一退出观察值：Some(时刻) 同时表示子进程按已验证条件自行退出（非超时强杀）
    /// 及实际观察时刻；结算与指标从同一值读取，避免两次发布不一致。
    exit_at: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    /// 本次客户端实际创建时刻（指标计时起点，不含启动门排队）。
    started_at: std::time::Instant,
    /// 句柄确认退出结论（时刻 + 是否自然退出），由 worker 在 drop 后按 confirmed_exit 写入。
    verdict: std::sync::Arc<std::sync::Mutex<Option<(std::time::Instant, bool)>>>,
}
impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}
impl DeliveryGuard {
    #[cfg(test)]
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }
    /// 客户端是否已自行退出（由回收线程持有原始句柄确认，区分超时强杀）。不触发 kill。
    #[allow(dead_code)] // 保留供隔离替身与指标路径核对
    pub(crate) fn exited(&self) -> bool {
        self.exit_at().is_some()
    }
    #[allow(dead_code)]
    pub(crate) fn exit_at(&self) -> Option<std::time::Instant> {
        self.exit_at.lock().ok().and_then(|g| *g)
    }
    pub(crate) fn started_at(&self) -> std::time::Instant {
        self.started_at
    }
    /// 仅在数据库锁外收尾。超预算仍由后台持有子进程、登记及许可。
    #[allow(dead_code)] // 保留供隔离替身路径；生产执行器已改 close_and_wait
    pub(crate) fn close(mut self) {
        let _ = self.stop.send(());
        let end = std::time::Instant::now() + Duration::from_secs(5);
        if let Some(worker) = self.worker.take() {
            while !worker.is_finished() && std::time::Instant::now() < end {
                thread::sleep(Duration::from_millis(5));
            }
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }

    /// 统一整体生命周期预算：`total` 同时覆盖自然等待与主动终止收尾，不在预算外追加等待。
    /// 逾期仍未确认退出时返回 Pending（后台回收线程继续持有句柄、排除登记与 Permit）。
    pub(crate) fn close_and_wait(mut self, total: Duration) -> ClientReclaim {
        const TERMINATE_RESERVE: Duration = Duration::from_secs(5);
        let started = std::time::Instant::now();
        let global_deadline = (started + total).min(self.started_at + Duration::from_secs(30));
        let natural_deadline = global_deadline
            .checked_sub(TERMINATE_RESERVE)
            .unwrap_or(started)
            .max(started);
        let mut requested = false;
        while self.worker.as_ref().is_some_and(|h| !h.is_finished()) {
            let now = std::time::Instant::now();
            if now >= global_deadline {
                return ClientReclaim::Pending;
            }
            if !requested && now >= natural_deadline {
                requested = true;
                let _ = self.stop.send(());
            }
            thread::sleep(
                Duration::from_millis(5).min(global_deadline.saturating_duration_since(now)),
            );
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(at) = self.independent.lock().ok().and_then(|v| *v) {
            return ClientReclaim::ExitObserved(at);
        }
        match self.verdict.lock().ok().and_then(|g| *g) {
            Some((at, true)) => ClientReclaim::NaturalExit(at),
            Some((at, false)) => ClientReclaim::Terminated(at),
            None => ClientReclaim::Pending,
        }
    }
}

pub(crate) struct LaunchJob<'a> {
    pub target: &'a Target,
    pub session: &'a str,
    pub queue_only: bool,
    pub body: &'a str,
    pub action: &'a str,
    pub receipt: receipt::Target<'a>,
}

#[cfg(windows)]
pub(crate) fn identities(cli: &VerifiedCli, cwd: &std::path::Path) -> Option<([u8; 32], [u8; 32])> {
    use sha2::{Digest, Sha256};
    if !cli.still_current() || !cwd.is_absolute() || !cli.path.is_absolute() {
        return None;
    }
    let m = std::fs::metadata(&cli.path).ok()?;
    let d = std::fs::metadata(cwd).ok()?;
    if !d.is_dir() || !cli.still_current() {
        return None;
    }
    let hash = |bytes: &[u8]| {
        let mut h = Sha256::new();
        h.update(bytes);
        h.finalize().into()
    };
    let modified = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    Some((
        hash(
            &[
                m.len().to_le_bytes().as_slice(),
                &modified.to_le_bytes(),
                cli.path.as_os_str().to_string_lossy().as_bytes(),
            ]
            .concat(),
        ),
        hash(cwd.as_os_str().to_string_lossy().as_bytes()),
    ))
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) fn identities(
    _cli: &VerifiedCli,
    _cwd: &std::path::Path,
) -> Option<([u8; 32], [u8; 32])> {
    None
}

#[cfg(target_os = "macos")]
pub(crate) fn identities(cli: &VerifiedCli, cwd: &std::path::Path) -> Option<([u8; 32], [u8; 32])> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    if !cli.still_current() || !cwd.is_absolute() || !cli.path.is_absolute() {
        return None;
    }
    let m = std::fs::metadata(&cli.path).ok()?;
    let d = std::fs::metadata(cwd).ok()?;
    if !d.is_dir() || !cli.still_current() {
        return None;
    }
    let hash = |fields: &[u64]| {
        let mut h = Sha256::new();
        for field in fields {
            h.update(field.to_be_bytes());
        }
        h.finalize().into()
    };
    Some((
        hash(&[
            m.dev(),
            m.ino(),
            m.size(),
            m.ctime() as u64,
            m.ctime_nsec() as u64,
        ]),
        hash(&[d.dev(), d.ino()]),
    ))
}

/// 文本发送专用。附件与其它操作需另审其对象及修订绑定。
pub(crate) fn binding(
    t: &Target,
    body: &str,
    objects: &[String],
    queue_only: bool,
) -> (String, String, String) {
    use crate::database::dao::antigravity_control::{digest, request_fingerprint, scope_key};
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let service = format!("{}:{}", t.peer.service.pid, t.peer.service.born);
    let scope = scope_key(&t.host, "cli", &hex(&t.workspace), &service, &t.peer.root);
    let view = digest(
        "view",
        &[
            &scope,
            &t.peer.view.pid.to_string(),
            &t.peer.view.born.to_string(),
            &hex(&t.program),
            &t.pairing.to_string(),
            &t.listener.to_string(),
            &t.settings.to_string(),
            &format!("{:?}", t.launch),
        ],
    );
    // 状态行普通刷新（order）不参与回合识别或请求指纹；只有稳定身份与真实回合字段参与。
    let payload = if queue_only {
        digest("text", &[body, "queue"])
    } else {
        digest("text", &[body, "direct", &t.turn])
    };
    let fingerprint =
        request_fingerprint(&t.device, &t.host, &scope, &view, "send", &payload, objects);
    (scope, view, fingerprint)
}

use crate::database::dao::antigravity_control::{self as ledger, NewAction, Reservation};
use receipt::Store;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AbortOutcome {
    Settled,
    Lost,
    Retry,
}

/// 仅 Fresh 可取得一次派发权。不借连接，不从重放结果恢复。
#[derive(Clone)]
#[must_use]
pub(crate) struct Fresh {
    lease: ledger::client::Lease,
    target: Target,
    session: String,
    action: String,
    fingerprint: String,
    created: i64,
    nonce: [u8; 32],
    execution: String,
    objects: Vec<String>,
}

/// 稳定同根等待键由主机、可信数据根命名空间、CLI 形态和原会话根共同确定。
/// 可变程序/安装指纹只留在物理归属与启动前校验，不参与业务等待键。
pub(crate) fn hold_key(t: &Target) -> String {
    ledger::send_hold_key(&t.host, &t.peer.binding.config, "cli", &t.peer.root)
}

pub(crate) fn ensure_send_hold_tx(
    tx: &rusqlite::Transaction<'_>,
    a: &NewAction,
    t: &Target,
) -> rusqlite::Result<bool> {
    ledger::acquire_send_hold_tx(tx, a, &hold_key(t), &t.peer.root)
}

fn send_hold_owned(
    c: &rusqlite::Connection,
    t: &Target,
    action: &str,
    scope: &str,
    view: &str,
) -> rusqlite::Result<bool> {
    ledger::send_hold_owned(c, &t.host, &hold_key(t), &t.device, action, scope, view)
}

pub(crate) fn reserve_direct(
    c: &rusqlite::Connection,
    a: &NewAction,
    t: &Target,
) -> rusqlite::Result<Result<Fresh, Reservation>> {
    reserve_direct_with(c, a, t, |_, _| Ok(()))
}

pub(crate) fn reserve_direct_with<E: From<rusqlite::Error>>(
    c: &rusqlite::Connection,
    a: &NewAction,
    t: &Target,
    register: impl FnOnce(&rusqlite::Transaction<'_>, &Reservation) -> Result<(), E>,
) -> Result<Result<Fresh, Reservation>, E> {
    let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
    let result = reserve_direct_tx(&tx, a, t, register)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) fn reserve_direct_tx<E: From<rusqlite::Error>>(
    tx: &rusqlite::Transaction<'_>,
    a: &NewAction,
    t: &Target,
    register: impl FnOnce(&rusqlite::Transaction<'_>, &Reservation) -> Result<(), E>,
) -> Result<Result<Fresh, Reservation>, E> {
    let (scope, view, _) = binding(t, "", &[], false);
    if a.phase != "reserved"
        || a.kind != "send"
        || a.device != t.device
        || a.host != t.host
        || a.scope != scope
        || a.view != view
        || t.op != Operation::Send
        || t.object.is_some()
    {
        return Ok(Err(Reservation::Conflict));
    }

    if (tool_changing() || ledger::client::busy(tx)?)
        && !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3)",
            rusqlite::params![a.device, a.host, a.action],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(Err(Reservation::Busy));
    }
    let status = ledger::reserve_tx(tx, a)?;
    if status == Reservation::Busy {
        register(tx, &status)?;

        return Ok(Err(status));
    }
    if status != Reservation::Fresh {
        return Ok(Err(status));
    }
    register(tx, &status)?;
    Ok(Ok(mint(tx, a, t, a.fingerprint.clone())?))
}

/// 仅供同一认领事务调用。原 HTTP 指纹保留，执行指纹绑定本次正式回合和正文。
pub(crate) fn claim_queued(
    tx: &rusqlite::Transaction<'_>,
    a: &NewAction,
    t: &Target,
    text: &str,
    ids: &[String],
) -> rusqlite::Result<Fresh> {
    if tool_changing() || ledger::client::busy(tx)? {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    let (scope, view, execution) = binding(t, text, ids, false);
    if scope != a.scope
        || view != a.view
        || a.device != t.device
        || a.host != t.host
        || t.op != Operation::Send
        || t.object.is_some()
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    ledger::checked(tx.execute("UPDATE agy_actions SET phase='reserved' WHERE device=?1 AND host=?2 AND action=?3 AND phase='queued' AND kind='send' AND scope=?4 AND view=?5 AND fingerprint=?6",
    rusqlite::params![a.device,a.host,a.action,scope,view,a.fingerprint])?)?;
    ledger::audit_phase(
        tx,
        (&a.device, &a.host, &a.action),
        "reserved",
        chrono::Utc::now().timestamp_millis(),
    )?;
    mint(tx, a, t, execution)
}

// 仅供原动作核对。执行时仍要求完整 binding 和本轮 Fresh。
pub(crate) fn physical(t: &Target) -> String {
    let mut original = t.clone();
    original.listener = 0;
    original.settings = 0;
    binding(&original, "", &[], true).1
}

fn mint(
    tx: &rusqlite::Transaction<'_>,
    a: &NewAction,
    t: &Target,
    execution: String,
) -> rusqlite::Result<Fresh> {
    if !ensure_send_hold_tx(tx, a, t)? {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    ledger::checked(tx.execute(
        "INSERT INTO agy_delivery_identity(device,host,action,physical,tool_epoch,binding_version)
        VALUES(?1,?2,?3,?4,?5,6)",
        rusqlite::params![
            a.device,
            a.host,
            a.action,
            physical(t),
            ledger::tool_epoch(tx)?
        ],
    )?)?;
    // 连接本地的一次凭据。换库、断连或重启后只能走恢复；每行仅可认领一次。
    tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS agy_claims(device TEXT,host TEXT,action TEXT,nonce BLOB NOT NULL,PRIMARY KEY(device,host,action))")?;
    let nonce = rand::random::<[u8; 32]>();
    ledger::checked(tx.execute(
        "INSERT INTO temp.agy_claims VALUES(?1,?2,?3,?4)",
        rusqlite::params![a.device, a.host, a.action, nonce],
    )?)?;

    Ok(Fresh {
        lease: ledger::client::Lease::reserve(tx, a, t, physical(t))?,
        objects: vec![],
        execution,
        target: t.clone(),
        session: a.session.clone(),
        action: a.action.clone(),
        fingerprint: a.fingerprint.clone(),
        created: a.created_ms,
        nonce,
    })
}
impl Fresh {
    // 原动作、回合指纹校验通过后才封存本次有序附件的最终正文。保留原账本指纹。
    pub(crate) fn seal_render(
        &mut self,
        text: &str,
        ids: &[String],
        body: &str,
    ) -> rusqlite::Result<()> {
        if self.execution != binding(&self.target, text, ids, false).2
            || ids.is_empty() && text != body
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        self.execution = binding(&self.target, body, ids, false).2;
        self.objects = ids.to_vec();
        Ok(())
    }

    fn matches(&self, job: &LaunchJob<'_>) -> bool {
        let (scope, view, fingerprint) =
            binding(job.target, job.body, &self.objects, job.queue_only);
        &self.target == job.target
            && !job.queue_only
            && job.session == self.session
            && job.action == self.action
            && job.receipt.root == job.target.peer.root
            && job.receipt.form == crate::session::ProcessForm::Cli
            && job.receipt.scope == scope
            && job.receipt.view == view
            && self.execution == fingerprint
    }
    fn owns(&self, tx: &rusqlite::Connection, from: &str) -> rusqlite::Result<bool> {
        let t = &self.target;
        let (scope, view, _) = binding(t, "", &[], false);
        tx.query_row("SELECT EXISTS(SELECT 1 FROM agy_actions JOIN temp.agy_claims USING(device,host,action)
        WHERE device=?1 AND host=?2 AND action=?3 AND session=?4 AND scope=?5 AND view=?6 AND kind='send' AND fingerprint=?7 AND phase=?8 AND created_ms=?9 AND native_ref IS NULL AND nonce=?10 AND
        ((phase='reserved' AND reason IS NULL) OR (phase='dispatching' AND reason='awaitingSubmit')))",
        rusqlite::params![t.device,t.host,self.action,self.session,scope,view,self.fingerprint,from,self.created,self.nonce],|r|r.get(0))
    }
    // 测试受控端在最终消费锁内重验原 nonce，期间回收或换代都不得再接受。
    #[cfg(test)]
    pub(crate) fn awaiting_submit(&self, c: &rusqlite::Connection) -> rusqlite::Result<bool> {
        Ok(self.owns(c, "dispatching")? && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM agy_delivery_identity WHERE device=?1 AND host=?2 AND action=?3 AND tool_epoch=?4)",
            rusqlite::params![self.target.device,self.target.host,self.action,ledger::tool_epoch(c)?],|r|r.get::<_,bool>(0))?)
    }
    fn release(&self, c: &rusqlite::Connection) -> rusqlite::Result<usize> {
        c.execute(
            "DELETE FROM temp.agy_claims WHERE device=?1 AND host=?2 AND action=?3 AND nonce=?4",
            rusqlite::params![
                self.target.device,
                self.target.host,
                self.action,
                self.nonce
            ],
        )
    }
    fn submitted(self, store: &impl Store) -> rusqlite::Result<bool> {
        store.with_db(|c| {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            let key = (
                self.target.device.as_str(),
                self.target.host.as_str(),
                self.action.as_str(),
            );
            let clear =
                "UPDATE agy_actions SET reason=NULL WHERE device=?1 AND host=?2 AND action=?3
                         AND phase='dispatching' AND reason='awaitingSubmit'";
            if !self.owns(&tx, "dispatching")?
                || self.release(&tx)? != 1
                || tx.execute(clear, key)? != 1
            {
                return Ok(false);
            }
            tx.commit()?;
            Ok(true)
        })
    }
    fn not_sent(self, store: &impl Store, from: &str) -> Outcome {
        self.not_sent_with_reason(store, from, None)
    }
    /// 在指定连接上完成未发结算与释放等待闸（同一 Immediate 事务）。
    /// 区分：已提交（含等待闸）、原 nonce 已失去所有权、以及仍持所有权但本次结算未生效（待重试）。
    fn abort_not_sent_on(
        &self,
        c: &rusqlite::Connection,
        from: &str,
        reason: Option<&str>,
    ) -> rusqlite::Result<AbortOutcome> {
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        let key = (
            self.target.device.as_str(),
            self.target.host.as_str(),
            self.action.as_str(),
        );
        if !self.owns(&tx, from)? {
            return Ok(AbortOutcome::Lost);
        }
        if !self.lease.complete(&tx, "notCreated", None, None, false)? {
            return Ok(AbortOutcome::Lost);
        }
        if self.release(&tx)? != 1
            || !ledger::settle_with_reason(&tx, key, from, "notSent", None, reason)?
        {
            // 事务回滚保留原 Fresh/nonce 责任，交回调用方排队重试，不能静默丢弃。
            return Ok(AbortOutcome::Retry);
        }
        crate::remote::antigravity_control::outbox::release_waiting(
            &tx,
            &self.target.device,
            &self.target.host,
            &self.action,
        )?;
        tx.commit()?;
        Ok(AbortOutcome::Settled)
    }
    /// 生产未发送路径：结算 notSent 与按所有者释放 lane 等待闸在同一事务完成。
    fn abort_not_sent_atomic(
        &self,
        store: &impl Store,
        from: &str,
        reason: Option<&str>,
    ) -> rusqlite::Result<AbortOutcome> {
        store.with_db(|c| self.abort_not_sent_on(c, from, reason))
    }
    fn not_sent_with_reason(self, store: &impl Store, from: &str, reason: Option<&str>) -> Outcome {
        match self.abort_not_sent_atomic(store, from, reason) {
            Ok(AbortOutcome::Settled) => Outcome::NotSent,
            _ => Outcome::Unknown,
        }
    }
}

#[cfg(test)]
pub(crate) fn launch<'a>(
    store: &impl Store,
    fresh: Fresh,
    job: &LaunchJob<'_>,
    cli: &VerifiedCli,
    permit: Option<Permit>,
    observe: impl FnOnce() -> Observation<'a>,
) -> Result<DeliveryGuard, Outcome> {
    if !fresh.matches(job) {
        return Err(abort_atomic(store, fresh, "reserved", None));
    }
    if evidence::blocked(job.target.launch, job.target.op).is_some() {
        return Err(abort_atomic(store, fresh, "reserved", None));
    }
    #[cfg(target_os = "macos")]
    {
        dispatch(store, fresh, job, cli, permit, |effect| {
            evidence::conditional_submit(job.target, observe(), effect)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (cli, permit, observe);
        Err(abort_atomic(store, fresh, "reserved", None))
    }
}

/// 只归组借用值。启动门、所有权、许可与授权仍按原顺序单独交接。
pub(crate) struct DevLaunchContext<'a, S> {
    pub(crate) store: &'a S,
    pub(crate) job: &'a LaunchJob<'a>,
    pub(crate) cli: &'a VerifiedCli,
    pub(crate) watermark: &'a receipt::Watermark,
    pub(crate) final_span: &'a mut Option<crate::services::antigravity_control::trace::Span>,
}

/// 开发实测发送入口：沿用同一真实客户端启动/回收链，但准入由桌面保存的开发实测
/// 授权决定（不伪造宿主条件提交或唯一动作关联；两者在 Proof 中保持 false）。
pub(crate) fn launch_dev(
    context: DevLaunchContext<'_, impl Store>,
    fresh: Fresh,
    permit: Option<Permit>,
    grant: evidence::LaunchGrant,
    #[cfg(any(target_os = "macos", windows))] prepared: supervisor::PreparedOwner,
    #[cfg(any(target_os = "macos", windows))] gate: LaunchGate,
    #[cfg(any(target_os = "macos", windows))] verify: impl FnOnce() -> bool,
) -> Result<DeliveryGuard, Outcome> {
    let store = context.store;
    if !fresh.matches(context.job) {
        return Err(abort_atomic(store, fresh, "reserved", None));
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        let target = grant.target().clone();
        dispatch_dev(context, fresh, permit, prepared, gate, verify, |effect| {
            let observation = evidence::Observation {
                current: &target,
                order: target.order,
                connected: true,
                authorized: true,
                eligible: true,
            };
            evidence::dev_submit_authorized(&grant, observation, effect)
        })
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (context, permit, grant);
        Err(abort_atomic(store, fresh, "reserved", None))
    }
}

/// 按所有者释放直发动作的 lane 等待闸（零命中视为幂等成功）。
/// 真实存储错误有限重试后返回给调用方记录，不静默吞掉。
pub(crate) fn release_owned_barrier_best_effort(
    store: &crate::remote::pairing::DeviceStore,
    host: &str,
    device: &str,
    action: &str,
) -> rusqlite::Result<()> {
    let mut last = Ok(());
    for attempt in 0..4 {
        let result = store.with_db(|c| {
            crate::remote::antigravity_control::outbox::release_waiting(c, device, host, action)
        });
        match result {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Err(e);
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
    last
}

struct SettleTask {
    fresh: Fresh,
    store: crate::remote::pairing::DeviceStore,
    from: String,
    reason: Option<String>,
    deadline: std::time::Instant,
    retry_at: std::time::Instant,
    backoff: Duration,
    timed_out_logged: bool,
}
struct SettleQueue {
    tasks: std::sync::Mutex<std::collections::VecDeque<SettleTask>>,
    wake: std::sync::Condvar,
}
static SETTLE_QUEUE: SettleQueue = SettleQueue {
    tasks: std::sync::Mutex::new(std::collections::VecDeque::new()),
    wake: std::sync::Condvar::new(),
};
static SETTLE_WORKER: AtomicBool = AtomicBool::new(false);
static SETTLE_START: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[cfg(any(
    test,
    all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")
))]
static SETTLE_SPAWN_FAILURES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
static SETTLE_SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
static SETTLE_BUDGET_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(30_000);

#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
pub(crate) fn fail_settle_spawn_once() {
    SETTLE_SPAWN_FAILURES.store(1, Ordering::SeqCst);
}

#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
pub(crate) fn settle_queue_has_action(action: &str) -> bool {
    let seen = SETTLE_SEEN
        .lock()
        .map(|seen| seen.iter().any(|entry| entry == action))
        .unwrap_or(false);
    if seen {
        return true;
    }
    let tasks = match SETTLE_QUEUE.tasks.lock() {
        Ok(tasks) => tasks,
        Err(poisoned) => poisoned.into_inner(),
    };
    tasks.iter().any(|task| task.fresh.action == action)
}

/// 任何正常读/视图/巡检可重入的生产恢复入口：队列有未结算任务时重启监督线程。
/// 不等待业务库，不写业务状态，也不产生新的动作。
pub(crate) fn resume_settle_queue() {
    let pending = match SETTLE_QUEUE.tasks.lock() {
        Ok(tasks) => !tasks.is_empty(),
        Err(poisoned) => !poisoned.into_inner().is_empty(),
    };
    if pending {
        ensure_settle_worker();
    }
}

fn settle_retry_budget() -> Duration {
    #[cfg(test)]
    {
        Duration::from_millis(SETTLE_BUDGET_MS.load(Ordering::SeqCst))
    }
    #[cfg(not(test))]
    {
        Duration::from_secs(30)
    }
}

/// 唯一结算监督线程：逐个以非阻塞方式尝试重试，不占数据库连接或启动门。
/// 单任务到期（默认 30s）后不丢弃责任，降为慢速重试直至成功或进程重启恢复。
fn settle_supervisor() {
    let mut tasks = match SETTLE_QUEUE.tasks.lock() {
        Ok(tasks) => tasks,
        Err(poisoned) => poisoned.into_inner(),
    };
    loop {
        let now = std::time::Instant::now();
        let mut ready = None;
        let mut next_due: Option<std::time::Instant> = None;
        for index in 0..tasks.len() {
            if tasks[index].retry_at <= now {
                ready = Some(tasks.remove(index).expect("index in range"));
                break;
            }
            next_due =
                Some(next_due.map_or(tasks[index].retry_at, |due| due.min(tasks[index].retry_at)));
        }
        let Some(mut task) = ready else {
            let wait = next_due
                .map(|due| due.saturating_duration_since(now))
                .unwrap_or(Duration::from_secs(5));
            tasks = match SETTLE_QUEUE.wake.wait_timeout(tasks, wait) {
                Ok((tasks, _)) => tasks,
                Err(poisoned) => poisoned.into_inner().0,
            };
            continue;
        };
        drop(tasks);
        let outcome = task.store.try_available(|c| {
            ledger::without_wait(c, || {
                task.fresh
                    .abort_not_sent_on(c, &task.from, task.reason.as_deref())
            })
        });
        tasks = match SETTLE_QUEUE.tasks.lock() {
            Ok(tasks) => tasks,
            Err(poisoned) => poisoned.into_inner(),
        };
        match outcome {
            Ok(Some(Ok(AbortOutcome::Settled))) | Ok(Some(Ok(AbortOutcome::Lost))) => {}
            _ => {
                let now = std::time::Instant::now();
                if now >= task.deadline {
                    if !task.timed_out_logged {
                        task.timed_out_logged = true;
                        log::warn!("Antigravity 未发结算重试超过预算，保留原责任并转为慢速重试");
                    }
                    task.backoff = Duration::from_secs(1);
                } else {
                    task.backoff = (task.backoff * 2).min(Duration::from_millis(250));
                }
                task.retry_at = std::time::Instant::now() + task.backoff;
                tasks.push_back(task);
            }
        }
    }
}

fn ensure_settle_worker() -> bool {
    if SETTLE_WORKER.load(Ordering::Acquire) {
        return true;
    }
    let _start = match SETTLE_START.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if SETTLE_WORKER.load(Ordering::Acquire) {
        return true;
    }
    #[cfg(any(
        test,
        all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")
    ))]
    if SETTLE_SPAWN_FAILURES
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
    {
        return false;
    }
    if thread::Builder::new()
        .name("agy-settle".into())
        .spawn(settle_supervisor)
        .is_ok()
    {
        SETTLE_WORKER.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

/// 结算因暂态存储错误失败时，把同一所有者/nonce 交给唯一监督队列；不重新观察或启动。
fn schedule_not_sent_retry(
    store: &impl Store,
    fresh: Fresh,
    from: &str,
    reason: Option<&str>,
) -> bool {
    let Some(handle) = store.retry_store() else {
        return false;
    };
    let now = std::time::Instant::now();
    let task = SettleTask {
        fresh,
        store: handle,
        from: from.to_owned(),
        reason: reason.map(str::to_owned),
        deadline: now + settle_retry_budget(),
        retry_at: now,
        backoff: Duration::from_millis(10),
        timed_out_logged: false,
    };
    let mut pushed = false;
    let pushed_action = task.fresh.action.clone();
    {
        let mut tasks = match SETTLE_QUEUE.tasks.lock() {
            Ok(tasks) => tasks,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !tasks.iter().any(|existing| {
            existing.fresh.nonce == task.fresh.nonce
                && existing.fresh.action == task.fresh.action
                && existing.fresh.target.device == task.fresh.target.device
                && existing.fresh.target.host == task.fresh.target.host
        }) {
            tasks.push_back(task);
            pushed = true;
        }
    }
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if pushed {
        if let Ok(mut seen) = SETTLE_SEEN.lock() {
            seen.push(pushed_action);
        }
    }
    #[cfg(not(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")))]
    let _ = (pushed, pushed_action);
    SETTLE_QUEUE.wake.notify_one();
    if !ensure_settle_worker() {
        log::warn!("Antigravity 未发结算已保留在队列，但监督线程暂不可用");
    }
    true
}

fn settle_not_sent(
    store: &impl Store,
    fresh: Fresh,
    from: &str,
    reason: Option<&str>,
) -> (rusqlite::Result<()>, bool) {
    // 首轮也不用阻塞借库/默认 SQLite busy timeout：拿不到连接或写锁就立刻移交监督队列。
    let outcome =
        store.try_db(|c| ledger::without_wait(c, || fresh.abort_not_sent_on(c, from, reason)));
    match outcome {
        Ok(Some(Ok(AbortOutcome::Settled))) => (Ok(()), false),
        Ok(Some(Ok(AbortOutcome::Lost))) => (Err(rusqlite::Error::QueryReturnedNoRows), false),
        Ok(Some(Ok(AbortOutcome::Retry))) => {
            let queued = schedule_not_sent_retry(store, fresh, from, reason);
            if !queued {
                log::warn!("Antigravity 未发结算未生效且无法安排重试");
            }
            (Err(rusqlite::Error::QueryReturnedNoRows), queued)
        }
        Ok(Some(Err(e))) => {
            let queued = schedule_not_sent_retry(store, fresh, from, reason);
            if !queued {
                log::warn!("Antigravity 未发结算失败且无法安排重试: {e}");
            }
            (Err(e), queued)
        }
        Ok(None) | Err(()) => {
            let queued = schedule_not_sent_retry(store, fresh, from, reason);
            if !queued {
                log::warn!("Antigravity 未发结算时设备库繁忙且无法安排重试");
            }
            (Err(rusqlite::Error::InvalidQuery), queued)
        }
    }
}

/// 可证明尚未启动客户端时统一结算 notSent；仍保留原动作幂等，不重发。
/// 结算与按所有者释放 lane 等待闸在同一事务完成；失败时已排队结算重试并返回错误。
pub(crate) fn abort_not_sent(
    store: &impl Store,
    fresh: Fresh,
    from: &str,
    reason: Option<&str>,
) -> rusqlite::Result<()> {
    settle_not_sent(store, fresh, from, reason).0
}

/// 启动器内部未发送分支：结算成功 NotSent；确定未创建但结算暂态失败且已排队重试
/// 返回 Settling，禁止上层当作可能已启动去写 unknown 抢走责任；其余保守 Unknown。
fn abort_atomic(store: &impl Store, fresh: Fresh, from: &str, reason: Option<&str>) -> Outcome {
    let (result, queued) = settle_not_sent(store, fresh, from, reason);
    match result {
        Ok(()) => Outcome::NotSent,
        Err(_) if queued => Outcome::Settling,
        Err(_) => Outcome::Unknown,
    }
}

#[cfg(any(target_os = "macos", windows))]
type SpawnResult = Result<DeliveryGuard, Outcome>;

/// 登记的正式文件目录也必须属于签票时的目录对象。不能用字符串相等代替复核。
#[cfg(any(target_os = "macos", windows))]
fn delivery_root<'a>(job: &'a LaunchJob<'_>) -> Result<&'a ConfigRoot, &'static str> {
    let binding = &job.target.peer.binding;
    let root = binding.config_identity.as_ref().ok_or("ticket_stale")?;
    #[cfg(windows)]
    if crate::monitor::hook_listener::cli_root::workspace_id(&job.target.peer.cwd)
        .ok_or("cli_unverified")?
        != binding.workspace_id.ok_or("cli_unverified")?
    {
        return Err("cli_unverified");
    }
    if !root.is_current()
        || !root.matches_dir(&binding.config)
        || !root.matches_dir(job.receipt.dir)
    {
        return Err("ticket_stale");
    }
    if !super::peer::lock_current(&job.target.peer) {
        return Err("peer_unverified");
    }
    Ok(root)
}

// 门外核实慢证据。实际创建前只检查本次已绑定的文件、目录、内核进程身份。
#[cfg(any(target_os = "macos", windows))]
enum SpawnCheck<'a> {
    Bound {
        job: &'a LaunchJob<'a>,
        reason: &'a std::cell::Cell<Option<&'static str>>,
    },
    #[cfg(test)]
    Fixture(&'a ConfigRoot),
}

#[cfg(any(target_os = "macos", windows))]
impl<'a> SpawnCheck<'a> {
    fn check(&self, cli: &VerifiedCli) -> Result<&'a ConfigRoot, Outcome> {
        match self {
            Self::Bound { job, reason } => {
                let t = job.target;
                let result = if cli.stamp != t.peer.binding.installed
                    || identities(cli, &t.peer.cwd) != Some((t.program, t.workspace))
                {
                    Err("cli_unverified")
                } else {
                    delivery_root(job)
                };
                result.map_err(|code| {
                    reason.set(Some(code));
                    Outcome::NotSent
                })
            }
            #[cfg(test)]
            Self::Fixture(root) => (root.is_current() && cli.still_current())
                .then_some(*root)
                .ok_or(Outcome::NotSent),
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
fn dispatch(
    store: &impl Store,
    fresh: Fresh,
    job: &LaunchJob<'_>,
    cli: &VerifiedCli,
    permit: Option<Permit>,
    submit: impl FnOnce(&mut dyn FnMut() -> SpawnResult) -> Result<SpawnResult, evidence::Blocked>,
) -> SpawnResult {
    if !fresh.matches(job) {
        return Err(abort_atomic(store, fresh, "reserved", Some("ticket_stale")));
    }
    let t = job.target;

    let key = (t.device.as_str(), t.host.as_str(), job.action);
    let Some(args) = cli_args(&t.peer.root, job.body) else {
        return Err(abort_atomic(store, fresh, "reserved", Some("spawn_failed")));
    };
    let Some(permit) = permit else {
        return Err(abort_atomic(store, fresh, "reserved", Some("permit_busy")));
    };
    if let Err(reason) = delivery_root(job) {
        return Err(abort_atomic(store, fresh, "reserved", Some(reason)));
    }
    if identities(cli, &t.peer.cwd) != Some((t.program, t.workspace)) {
        return Err(abort_atomic(
            store,
            fresh,
            "reserved",
            Some("cli_unverified"),
        ));
    }
    match store.with_db(|c| send_hold_owned(c, t, job.action, job.receipt.scope, job.receipt.view))
    {
        Ok(true) => {}
        Ok(false) => return Err(abort_atomic(store, fresh, "reserved", Some("ticket_stale"))),
        Err(_) => {
            return Err(abort_atomic(
                store,
                fresh,
                "reserved",
                Some("ledger_unavailable"),
            ))
        }
    }
    if !matches!(
        receipt::begin_if(store, key, &job.receipt, true, |tx| fresh
            .owns(tx, "reserved")),
        Ok(true)
    ) {
        return Err(abort_atomic(
            store,
            fresh,
            "reserved",
            Some("watermark_failed"),
        ));
    }
    {
        let mut active = permit.recovery.0.lock().unwrap_or_else(|e| e.into_inner());
        active.device = Some(t.device.clone());
        active.root_key = Some(hold_key(t));
        active.listener = Some(t.listener);
    }
    let mut resources = Some((args, permit));
    let mut attempted = false;
    let abort_reason = std::cell::Cell::new(None::<&'static str>);
    let result = submit(&mut || {
        let (args, permit) = resources.take().ok_or(Outcome::Unknown)?;
        if identities(cli, &t.peer.cwd) != Some((t.program, t.workspace)) {
            abort_reason.set(Some("cli_unverified"));
            return Err(Outcome::NotSent);
        }
        let mut guard = start(
            SpawnCheck::Bound {
                job,
                reason: &abort_reason,
            },
            cli,
            &t.peer.cwd,
            args,
            permit,
            Duration::from_secs(30),
            &mut attempted,
        )?;
        guard.owner = Some(receipt::owner(key, &job.receipt));
        Ok(guard)
    })
    .unwrap_or(Err(Outcome::Unknown));
    if !attempted {
        return Err(abort_atomic(
            store,
            fresh,
            "dispatching",
            Some(abort_reason.get().unwrap_or("spawn_failed")),
        ));
    }
    if !matches!(fresh.submitted(store), Ok(true)) {
        return Err(Outcome::Unknown);
    }
    if result.is_err() {
        let _ = receipt::reconcile(store, key, &job.receipt, false, false, &[], || false);
        return Err(Outcome::Unknown);
    }
    result
}
#[cfg(any(target_os = "macos", windows))]
fn dispatch_dev(
    context: DevLaunchContext<'_, impl Store>,
    fresh: Fresh,
    permit: Option<Permit>,
    prepared: supervisor::PreparedOwner,
    gate: LaunchGate,
    verify: impl FnOnce() -> bool,
    submit: impl FnOnce(&mut dyn FnMut() -> SpawnResult) -> Result<SpawnResult, evidence::Blocked>,
) -> SpawnResult {
    let DevLaunchContext {
        store,
        job,
        cli,
        watermark,
        final_span,
    } = context;
    if !fresh.matches(job) {
        return Err(abort_atomic(store, fresh, "reserved", Some("ticket_stale")));
    }
    let t = job.target;
    let key = (t.device.as_str(), t.host.as_str(), job.action);
    let Some(_args) = cli_args(&t.peer.root, job.body) else {
        return Err(abort_atomic(store, fresh, "reserved", Some("spawn_failed")));
    };
    let Some(permit) = permit else {
        return Err(abort_atomic(store, fresh, "reserved", Some("permit_busy")));
    };
    if let Err(reason) = delivery_root(job) {
        return Err(abort_atomic(store, fresh, "reserved", Some(reason)));
    }
    if identities(cli, &t.peer.cwd) != Some((t.program, t.workspace)) {
        return Err(abort_atomic(
            store,
            fresh,
            "reserved",
            Some("cli_unverified"),
        ));
    }
    match store.with_db(|c| send_hold_owned(c, t, job.action, job.receipt.scope, job.receipt.view))
    {
        Ok(true) => {}
        Ok(false) => return Err(abort_atomic(store, fresh, "reserved", Some("ticket_stale"))),
        Err(_) => {
            return Err(abort_atomic(
                store,
                fresh,
                "reserved",
                Some("ledger_unavailable"),
            ))
        }
    }
    if !matches!(
        receipt::begin_prepared_if(store, key, &job.receipt, watermark, true, |tx| {
            Ok(fresh.owns(tx, "reserved")?
                && send_hold_owned(tx, t, job.action, job.receipt.scope, job.receipt.view)?
                && prepared.arm(tx, &fresh)?)
        }),
        Ok(true)
    ) {
        return Err(abort_atomic(
            store,
            fresh,
            "reserved",
            Some("watermark_failed"),
        ));
    }
    let mut resources = Some((prepared, permit, gate, verify));
    let mut attempted = false;
    let abort_reason = std::cell::Cell::new(None::<&'static str>);
    let result = submit(&mut || {
        let (mut prepared, permit, gate, verify) = resources.take().ok_or(Outcome::Unknown)?;
        if identities(cli, &t.peer.cwd) != Some((t.program, t.workspace)) {
            abort_reason.set(Some("cli_unverified"));
            return Err(Outcome::NotSent);
        }
        if !watermark.current(&job.receipt) {
            abort_reason.set(Some("watermark_failed"));
            return Err(Outcome::NotSent);
        }
        SpawnCheck::Bound {
            job,
            reason: &abort_reason,
        }
        .check(cli)?;
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        if crate::r6_harness::flow::fail_final_launch() {
            return Err(Outcome::NotSent);
        }
        if !prepared.authorize(&permit, job) {
            return Err(Outcome::NotSent);
        }
        drop(gate);
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        crate::r6_harness::client::armed();
        // 已批准不代表已消费。交接期间的原窗、双侧对端、同根竞争及权限均须重验。
        if !verify() || !watermark.current(&job.receipt) {
            abort_reason.set(Some("ticket_stale"));
            return Err(Outcome::NotSent);
        }
        let trace = final_span
            .take()
            .map(|s| {
                let ctx = s.context();
                s.ok();
                ctx
            })
            .unwrap_or_else(super::trace::Trace::current);
        let span = trace.begin("C2.05");
        let mut guard = match prepared.activate(fresh.lease.clone(), permit, &mut attempted) {
            Ok(g) => {
                #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
                if crate::r6_harness::active() {
                    let mut checked = std::process::Command::new(&cli.path);
                    crate::r6_harness::flow::adapt(&mut checked, &t.peer.cwd, &_args);
                }
                span.ok();
                g
            }
            Err(e) => {
                span.end(
                    if attempted {
                        super::trace::Outcome::Unknown
                    } else {
                        super::trace::Outcome::Blocked
                    },
                    if attempted {
                        "spawn_uncertain"
                    } else {
                        "worker_failed"
                    },
                );
                return Err(e);
            }
        };
        guard.owner = Some(receipt::owner(key, &job.receipt));
        Ok(guard)
    })
    .unwrap_or(Err(Outcome::Unknown));
    if !attempted {
        return Err(abort_atomic(
            store,
            fresh,
            "dispatching",
            Some(abort_reason.get().unwrap_or("spawn_failed")),
        ));
    }
    if !matches!(fresh.submitted(store), Ok(true)) {
        return Err(Outcome::Unknown);
    }
    if result.is_err() {
        let _ = receipt::reconcile(store, key, &job.receipt, false, false, &[], || false);
        return Err(Outcome::Unknown);
    }
    result
}

impl DeliveryGuard {
    /// 调用者仅提供同实例正式关联。资源寿命不推断回执超时。
    pub(crate) fn finish(
        &self,
        c: &impl Store,
        job: &LaunchJob<'_>,
        links: &[receipt::Link],
        current: impl FnMut() -> bool,
    ) -> Result<Outcome, Outcome> {
        let t = job.target;
        let key = (t.device.as_str(), t.host.as_str(), job.action);
        if self.owner.as_ref() != Some(&receipt::owner(key, &job.receipt)) {
            return Err(Outcome::Unknown);
        }
        let phase = receipt::reconcile(c, key, &job.receipt, false, false, links, current)
            .map_err(|_| Outcome::Unknown)?;
        Ok(match phase.as_str() {
            "applied" => Outcome::Applied,
            "accepted" => Outcome::Accepted,
            _ => Outcome::Unknown,
        })
    }
}
#[cfg(all(test, any(target_os = "macos", windows)))]
fn start(
    check: SpawnCheck<'_>,
    cli: &VerifiedCli,
    cwd: &std::path::Path,
    args: Vec<String>,
    permit: Permit,
    limit: Duration,
    attempted: &mut bool,
) -> Result<DeliveryGuard, Outcome> {
    start_checked(
        check,
        cli,
        cwd,
        args,
        permit,
        limit,
        attempted,
        None,
        |child| view::process(child.pid()).map(|p| p.born),
    )
}

#[cfg(all(test, any(target_os = "macos", windows)))]
fn start_with_birth(
    check: SpawnCheck<'_>,
    cli: &VerifiedCli,
    cwd: &std::path::Path,
    args: Vec<String>,
    permit: Permit,
    limit: Duration,
    attempted: &mut bool,
    birth: impl FnOnce(&mut PlatformClient) -> Option<u64>,
) -> Result<DeliveryGuard, Outcome> {
    start_checked(check, cli, cwd, args, permit, limit, attempted, None, birth)
}

#[cfg(all(test, any(target_os = "macos", windows)))]
#[allow(clippy::too_many_arguments)]
fn start_checked(
    check: SpawnCheck<'_>,
    cli: &VerifiedCli,
    cwd: &std::path::Path,
    args: Vec<String>,
    permit: Permit,
    limit: Duration,
    attempted: &mut bool,
    final_span: Option<&mut Option<crate::services::antigravity_control::trace::Span>>,
    birth: impl FnOnce(&mut PlatformClient) -> Option<u64>,
) -> Result<DeliveryGuard, Outcome> {
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if crate::r6_harness::active() && !crate::r6_harness::flow::client_allowed() {
        // 影子用例无权创建客户端。即使资格意外放行也先失败退出。
        eprintln!("unexpected client launch in shadow case");
        std::process::exit(90);
    }
    #[cfg(windows)]
    if !windows_argv_within_limit(&cli.path, &args) {
        match &check {
            SpawnCheck::Bound { reason, .. } => reason.set(Some("spawn_failed")),
            #[cfg(test)]
            SpawnCheck::Fixture(_) => {}
        }
        return Err(Outcome::NotSent);
    }
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if crate::r6_harness::flow::fail_final_launch() {
        return Err(Outcome::NotSent);
    }
    let mut cmd = std::process::Command::new(&cli.path);
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if crate::r6_harness::active() {
        if crate::r6_harness::flow::fail_external_spawn() {
            // 仅把真实启动命令替换为不存在映像，让 PlatformClient::spawn 在 OS 创建边界返回错误；
            // 不在此处伪造 trace 或结果分类，由生产 Err 分支记录 C2.05 并结算。
            crate::r6_harness::flow::break_external_spawn(&mut cmd);
        } else {
            crate::r6_harness::flow::adapt(&mut cmd, cwd, &args);
        }
    }
    cmd.current_dir(cwd).args(args);
    let root = match &check {
        SpawnCheck::Bound { job, .. } => job
            .target
            .peer
            .binding
            .config_identity
            .as_ref()
            .ok_or(Outcome::NotSent)?,
        #[cfg(test)]
        SpawnCheck::Fixture(root) => root,
    };
    root.apply(&mut cmd);
    // 先保证有回收线程，再创建子进程。即使读取出生失败也只在后台等待。
    struct Owned {
        client: PlatformClient,
    }
    let (stop, rx) = mpsc::channel();
    {
        let mut active = permit.recovery.0.lock().map_err(|_| Outcome::NotSent)?;
        if active.cancelled {
            return Err(Outcome::NotSent);
        }
        active.stop = Some(stop.clone());
    }
    let exit_at = std::sync::Arc::new(std::sync::Mutex::new(None));
    let exit_at_flag = exit_at.clone();
    let verdict: std::sync::Arc<std::sync::Mutex<Option<(std::time::Instant, bool)>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let verdict_flag = verdict.clone();
    let (handoff, owned) = mpsc::channel::<Owned>();
    let worker = thread::Builder::new()
        .spawn(move || {
            let Ok(mut owned) = owned.recv() else { return };
            #[cfg(test)]
            {
                REAP_COUNTS.lock().unwrap()[1] += 1;
            }
            let deadline = std::time::Instant::now() + limit;
            let mut stop_received = false;
            while std::time::Instant::now() < deadline && owned.client.pump() {
                if !matches!(
                    rx.recv_timeout(Duration::from_millis(5)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    stop_received = true;
                    break;
                }
            }
            // 仅由原始子进程句柄确认已退出才算退出（PTY EOF/读错误/ECHILD 不算）；
            // drop 期间的 poll 成功也计入 confirmed。stop 前且未主动终止=自然退出。
            #[cfg(windows)]
            owned.client.bind_verdict(verdict_flag.clone());
            let forced = owned.client.forced_arc();
            let natural_before_drop = !stop_received
                && !forced.load(Ordering::Acquire)
                && owned.client.has_exited()
                && std::time::Instant::now() <= deadline;
            if natural_before_drop {
                if let Ok(mut slot) = exit_at_flag.lock() {
                    *slot = Some(std::time::Instant::now());
                }
            }
            let confirmed_arc = owned.client.confirmed_arc();
            drop(owned.client);
            let confirmed_at = confirmed_arc.lock().ok().and_then(|g| *g);
            if let Some(at) = confirmed_at {
                if let Ok(mut slot) = verdict_flag.lock() {
                    if slot.is_none() {
                        *slot = Some((at, !stop_received && !forced.load(Ordering::Acquire)));
                    }
                }
            }
            #[cfg(test)]
            {
                REAP_COUNTS.lock().unwrap()[2] += 1;
            }
        })
        .map_err(|_| Outcome::NotSent)?;
    let mut final_span = final_span;
    let spawned = launch::spawn_delivery(|| {
        check.check(cli)?;
        let launch_trace = final_span
            .as_deref_mut()
            .and_then(|slot| slot.take())
            .map(|span| {
                let trace = span.context();
                span.ok();
                trace
            })
            .unwrap_or_else(crate::services::antigravity_control::trace::Trace::current);
        let launch_span = launch_trace.begin("C2.05");
        let mut client = match PlatformClient::spawn(cmd) {
            Ok(client) => {
                launch_span.ok();
                client
            }
            Err(_) => {
                launch_span.end(
                    crate::services::antigravity_control::trace::Outcome::Blocked,
                    "worker_failed",
                );
                return Err(Outcome::NotSent);
            }
        };
        // 起点紧贴实际创建成功，不含出生时间查询与登记耗时。
        let spawned_at = std::time::Instant::now();
        *attempted = true;
        #[cfg(test)]
        {
            REAP_COUNTS.lock().unwrap()[0] += 1;
        }
        let pid = client.pid();
        let born = birth(&mut client);
        Ok(((client, pid, born, spawned_at), pid, born))
    });
    let ((mut client, pid, born, spawned_at), registration) = spawned?;
    client.register(registration, born, permit);
    #[cfg(windows)]
    client.bind_verdict(verdict.clone());
    handoff
        .send(Owned { client })
        .map_err(|_| Outcome::Unknown)?;
    let Some(born) = born else {
        let _ = stop.send(());
        return Err(Outcome::Unknown);
    };
    Ok(DeliveryGuard {
        capture: None,
        independent: Default::default(),
        owner: None,
        pid,
        born,
        stop,
        worker: Some(worker),
        exit_at,
        started_at: spawned_at,
        verdict,
    })
}
#[cfg(all(test, target_os = "macos"))]
pub(super) fn shadow_root_client(
    root: &ConfigRoot,
    path: &std::path::Path,
) -> Result<DeliveryGuard, Outcome> {
    let cli = VerifiedCli::pin(path.into()).unwrap();
    let mut attempted = false;
    let result = start(
        SpawnCheck::Fixture(root),
        &cli,
        path.parent().unwrap(),
        cli_args("test-session", "shadow").unwrap(),
        Permit::take().unwrap(),
        Duration::from_secs(5),
        &mut attempted,
    );
    assert_eq!(attempted, result.is_ok());
    result
}

#[cfg(all(test, target_os = "macos"))]
pub(super) fn assert_expired_at_spawn(peer: &super::peer::Peer) {
    let cli = VerifiedCli::pin(std::env::current_exe().unwrap()).unwrap();
    let mut target = evidence::fixture_target();
    target.peer = peer.clone();
    (target.program, target.workspace) = identities(&cli, &peer.cwd).unwrap();
    let job = LaunchJob {
        target: &target,
        session: "fixture",
        queue_only: false,
        body: "shadow",
        action: "expired",
        receipt: receipt::Target {
            dir: &peer.binding.config,
            root: &peer.root,
            form: crate::session::ProcessForm::Cli,
            scope: "",
            view: "",
        },
    };
    let reason = std::cell::Cell::new(None);
    let mut attempted = false;
    let result = start(
        SpawnCheck::Bound {
            job: &job,
            reason: &reason,
        },
        &cli,
        &peer.cwd,
        vec!["--list".into()],
        Permit::take().unwrap(),
        Duration::from_secs(1),
        &mut attempted,
    );
    assert!(!attempted && matches!(result, Err(Outcome::NotSent)));
    assert_eq!(reason.get(), Some("peer_unverified"));
}

// 先声明测试互斥锁和临时目录，再声明这个守卫，最后创建客户端。
// 断言失败时先释放客户端，再等待回收，确认许可归还后才删除目录和释放测试锁。
#[cfg(all(test, target_os = "macos"))]
struct ReapFixtures;

#[cfg(all(test, target_os = "macos"))]
impl ReapFixtures {
    fn returned() -> bool {
        let end = std::time::Instant::now() + Duration::from_secs(12);
        while BUSY.load(Ordering::Acquire) && std::time::Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        !BUSY.load(Ordering::Acquire)
    }
}
#[cfg(all(test, target_os = "macos"))]
impl Drop for ReapFixtures {
    fn drop(&mut self) {
        if !Self::returned() {
            if thread::panicking() {
                eprintln!("fixture permit still held during unwind");
            } else {
                panic!("fixture permit still held");
            }
        }
    }
}
#[cfg(all(test, target_os = "macos"))]
#[test]
fn agy_p4_t13_ready_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private-fixture-name");
    for state in ["running", "exited-error", "unknown"] {
        let error = check_ready(&path, Duration::ZERO, || state).unwrap_err();
        assert!(error.contains("elapsed_ms="));
        assert!(error.contains("exists=false len=unknown"));
        assert!(error.contains(&format!("child={state}")));
        assert!(!error.contains("private-fixture-name"));
    }
    for data in [b"1".as_slice(), b"XX", b"1\nX"] {
        std::fs::write(&path, data).unwrap();
        let error = check_ready(&path, Duration::ZERO, || "running").unwrap_err();
        assert!(error.contains(&format!("exists=true len={}", data.len())));
        assert!(!error.contains("XX"));
    }
    std::fs::write(&path, b"1\n").unwrap();
    check_ready(&path, Duration::ZERO, || panic!("unexpected child probe")).unwrap();
}

#[cfg(all(test, target_os = "macos"))]
fn check_ready(
    path: &std::path::Path,
    budget: Duration,
    child_state: impl FnOnce() -> &'static str,
) -> Result<(), String> {
    let start = std::time::Instant::now();
    let deadline = start + budget;
    loop {
        let detail = match std::fs::read(path) {
            Ok(data) if data == b"1\n" => return Ok(()),
            Ok(data) if b"1\n".starts_with(&data) && std::time::Instant::now() < deadline => None,
            Ok(data) => Some(format!("exists=true len={}", data.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let expired = std::time::Instant::now() >= deadline;
                expired.then(|| "exists=false len=unknown".to_owned())
            }
            Err(e) => Some(format!("exists=unknown len=unknown read={:?}", e.kind())),
        };
        if let Some(detail) = detail {
            return Err(format!(
                "fixture ready failed elapsed_ms={} {detail} child={}",
                start.elapsed().as_millis(),
                child_state()
            ));
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(all(test, target_os = "macos"))]
#[track_caller]
fn wait_for_birth_ready(path: &std::path::Path, child: &mut macos::Client) {
    if let Err(error) = check_ready(path, Duration::from_secs(2), || child.fixture_state()) {
        panic!("{error}");
    }
}

#[cfg(all(test, target_os = "macos"))]
#[track_caller]
fn wait_for_record(path: &std::path::Path, expected: &[u8]) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match std::fs::read(path) {
            Ok(actual) if actual == expected => return,
            Ok(actual) => {
                assert!(
                    expected.starts_with(&actual) && std::time::Instant::now() < deadline,
                    "fixture record length {}, expected {} bytes",
                    actual.len(),
                    expected.len()
                );
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && std::time::Instant::now() < deadline =>
            {
                ()
            }
            Err(e) => panic!("fixture record read failed: {:?}", e.kind()),
        }
        thread::sleep(Duration::from_millis(5));
    }
}
#[cfg(all(test, target_os = "macos"))]
#[track_caller]
fn commit_first_count(dir: &std::path::Path) {
    let count = dir.join("count");
    // 打开计数文件时尚未写入。确认父进程确实观察到了这个窗口再放行写入。
    wait_for_record(&count, b"");
    std::fs::write(dir.join("commit"), b"").unwrap();
    wait_for_record(&count, b"1\n");
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agy_r6_t11_windows_argv_limits() {
        let program = std::path::Path::new("C:\\agy\\bin\\agy.exe");
        // 独立预期：argv0 总加引号（18 UTF-16 单元 + 2 引号 + 末尾 NUL = 21）。
        let base = 21usize;
        assert_eq!(windows_command_line_units(program, &[]), Some(base));
        let room = 32767usize.checked_sub(base + 1).unwrap();
        let mut arg = "a".repeat(room);
        assert_eq!(
            windows_command_line_units(program, &[arg.clone()]),
            Some(32767)
        );
        assert!(windows_argv_within_limit(program, &[arg.clone()]));
        arg.push('a');
        assert_eq!(
            windows_command_line_units(program, &[arg.clone()]),
            Some(32768)
        );
        assert!(!windows_argv_within_limit(program, &[arg]));
        assert_eq!(
            windows_command_line_units(program, &["a b".into()]),
            Some(27)
        );
        assert_eq!(
            windows_command_line_units(program, &["a b\\".into()]),
            Some(29)
        );
        // 无空白内嵌双引号：只转义引号（前有 1 个反斜杠时为 3 个），不加外层引号。
        assert_eq!(
            windows_command_line_units(program, &["a\\\"b".into()]),
            Some(28)
        );
        assert_eq!(
            windows_command_line_units(program, &["a\"b".into()]),
            Some(26)
        );
        // 无空白尾反斜杠不从外层引号收尾，原样保留 1 个单元。
        assert_eq!(
            windows_command_line_units(program, &["a\\".into()]),
            Some(24)
        );
        // 空格程序路径（18 单元）与 UTF-16 代理对（emoji 2 单元）独立计数。
        assert_eq!(
            windows_command_line_units(std::path::Path::new("C:\\agy dir\\agy.exe"), &[]),
            Some(21)
        );
        assert_eq!(
            windows_command_line_units(program, &["😀".into()]),
            Some(24)
        );
        assert_eq!(windows_command_line_units(program, &["a\0b".into()]), None);
    }

    #[test]
    fn agy_r6_t11_hold_key_stable_across_physical_changes() {
        let t = evidence::fixture_target();
        let base = hold_key(&t);
        let mut changed = t.clone();
        changed.program = [9; 32];
        changed.workspace = [8; 32];
        changed.peer.view.pid += 1;
        changed.peer.view.born += 1;
        changed.peer.service.pid += 1;
        changed.peer.service.born += 1;
        changed.device = "another-device".into();
        changed.pairing += 1;
        changed.listener += 1;
        assert_eq!(base, hold_key(&changed));
        let mut other_root = t.clone();
        other_root.peer.root = "other-root".into();
        assert_ne!(base, hold_key(&other_root));
        let mut other_data = t.clone();
        other_data.peer.binding.config = "/other-data-root".into();
        assert_ne!(base, hold_key(&other_data));
    }

    #[test]
    fn agy_r6_t11_settle_supervisor() {
        let base = tempfile::Builder::new()
            .prefix("agy-r6-settle-")
            .tempdir()
            .unwrap();
        let home = base.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new(exe)
            .current_dir(&home)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("CFFIXED_USER_HOME", &home)
            .env("TUVIS_HOME", &home)
            .env("TMPDIR", &home)
            .args([
                "--exact",
                "services::antigravity_control::transport::tests::agy_r6_t11_settle_supervisor_body",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "settle supervisor body failed: {status}");
    }

    #[test]
    #[ignore = "由 agy_r6_t11_settle_supervisor 在干净子进程运行"]
    fn agy_r6_t11_settle_supervisor_body() {
        use crate::{
            database::{dao::antigravity_control as ledger, schema},
            remote::pairing::DeviceStore,
        };
        use std::time::Instant;
        let make = |store: &DeviceStore, action: &str| -> (Target, Fresh) {
            let mut t = evidence::fixture_target();
            t.device = ledger::device_key("settle-device");
            let (scope, view, fp) = binding(&t, "body", &[], false);
            let a = NewAction {
                device: t.device.clone(),
                device_name: "test".into(),
                host: t.host.clone(),
                action: action.into(),
                session: "card".into(),
                scope,
                view,
                kind: "send".into(),
                fingerprint: fp,
                phase: "reserved".into(),
                created_ms: 1,
            };
            let fresh = store.with(|c| {
                schema::init(c).unwrap();
                ledger::init_control(c).unwrap();
                reserve_direct(c, &a, &t).unwrap().unwrap()
            });
            (t, fresh)
        };
        let phase = |store: &DeviceStore, t: &Target, action: &str| -> String {
            store.with(|c| ledger::phase(c, (&t.device, &t.host, action)).unwrap())
        };
        let holds = |store: &DeviceStore| -> i64 {
            store.with(|c| {
                c.query_row("SELECT COUNT(*) FROM agy_send_holds", [], |r| r.get(0))
                    .unwrap()
            })
        };
        let wait_phase = |store: &DeviceStore, t: &Target, action: &str, want: &str| -> bool {
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                if phase(store, t, action) == want {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            false
        };
        const BLOCK: &str = "CREATE TEMP TRIGGER block_settle BEFORE UPDATE OF phase ON agy_actions WHEN NEW.phase='notSent' BEGIN SELECT RAISE(ABORT,'blocked'); END";

        // 1. 监督线程创建失败时，原任务仍归属队列；后续恢复后完成 notSent 结算并释放 hold。
        let store = DeviceStore::memory();
        let (t, fresh) = make(&store, "spawnfail");
        store.with(|c| c.execute_batch(BLOCK).unwrap());
        SETTLE_SPAWN_FAILURES.store(1, Ordering::SeqCst);
        let (result, queued) = settle_not_sent(&store, fresh, "reserved", Some("test"));
        assert!(result.is_err() && queued);
        assert!(!SETTLE_WORKER.load(Ordering::Acquire));
        store.with(|c| c.execute_batch("DROP TRIGGER block_settle").unwrap());
        resume_settle_queue();
        assert!(wait_phase(&store, &t, "spawnfail", "notSent"));
        assert_eq!(holds(&store), 0);

        // 2. 预算耗尽不丢责任：到期后慢速重试，数据库恢复后仍完成 notSent 并释放 hold。
        let store = DeviceStore::memory();
        let (t, fresh) = make(&store, "budget");
        store.with(|c| c.execute_batch(BLOCK).unwrap());
        SETTLE_BUDGET_MS.store(60, Ordering::SeqCst);
        let (result, queued) = settle_not_sent(&store, fresh, "reserved", Some("budget"));
        assert!(result.is_err() && queued);
        let expired = {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let seen = SETTLE_QUEUE
                    .tasks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .any(|task| task.fresh.action == "budget" && task.timed_out_logged);
                if seen {
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                thread::sleep(Duration::from_millis(10));
            }
        };
        assert!(expired, "budget expiry must retain supervised ownership");
        assert_eq!(phase(&store, &t, "budget"), "reserved");
        store.with(|c| c.execute_batch("DROP TRIGGER block_settle").unwrap());
        assert!(wait_phase(&store, &t, "budget", "notSent"));
        assert_eq!(holds(&store), 0);
        SETTLE_BUDGET_MS.store(30_000, Ordering::SeqCst);

        // 3. 设备库连接互斥被占用时使用非阻塞借库；占锁线程释放后恢复结算。
        let store = DeviceStore::memory();
        let (t, fresh) = make(&store, "contended");
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let held = store.clone();
        let holder = thread::spawn(move || {
            held.with(|_| {
                locked_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            });
        });
        locked_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(schedule_not_sent_retry(
            &store,
            fresh,
            "reserved",
            Some("contended")
        ));
        thread::sleep(Duration::from_millis(55));
        let supervised = SETTLE_QUEUE
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|task| task.fresh.action == "contended");
        assert!(
            supervised,
            "settle worker must keep task queued without holding the busy store"
        );
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(wait_phase(&store, &t, "contended", "notSent"));
        assert_eq!(holds(&store), 0);

        // 4. 持有所有权但 notSent 更新零行（RAISE(IGNORE)）：必须排队重试而非丢弃责任。
        let store = DeviceStore::memory();
        let (t, fresh) = make(&store, "zerorow");
        store.with(|c| {
            c.execute_batch(
                "CREATE TEMP TRIGGER ignore_settle BEFORE UPDATE OF phase ON agy_actions \
                 WHEN NEW.phase='notSent' BEGIN SELECT RAISE(IGNORE); END",
            )
            .unwrap()
        });
        let (result, queued) = settle_not_sent(&store, fresh, "reserved", Some("zerorow"));
        assert!(result.is_err() && queued);
        thread::sleep(Duration::from_millis(40));
        assert_eq!(phase(&store, &t, "zerorow"), "reserved");
        store.with(|c| c.execute_batch("DROP TRIGGER ignore_settle").unwrap());
        assert!(wait_phase(&store, &t, "zerorow", "notSent"));
        assert_eq!(holds(&store), 0);
    }

    #[test]
    fn agy_r6_t11_permit_root_same_root_across_devices() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let permit = Permit::take().expect("permit");
        {
            let mut recovery = permit.recovery.0.lock().unwrap();
            recovery.device = Some("device-a".into());
            recovery.root_key = Some("root-a".into());
        }
        assert!(permit_busy_for_root("root-a"));
        assert!(!permit_busy_for_root("root-b"));
        assert!(permit_busy_for("device-a"));
        assert!(!permit_busy_for("device-b"));
        drop(permit);
        assert!(!permit_busy_for_root("root-a"));
    }

    #[test]
    fn agy_p4_t13_fixed_argv() {
        assert_eq!(
            cli_args("abc-9", "--server & 你好").unwrap(),
            [
                "--server",
                "--conversation",
                "abc-9",
                "--prompt-interactive=--server & 你好"
            ]
        );
        for root in ["../x", "-x", "x\0", "x/y"] {
            assert!(cli_args(root, "test").is_none());
        }
        for body in [" ", "a\0b"] {
            assert!(cli_args("x", body).is_none());
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn agy_p4_t13_client() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let _reap = ReapFixtures;
        let before = *REAP_COUNTS.lock().unwrap();
        let exe = dir.path().join("fixture");
        fs::write(&exe,r#"#!/bin/bash
[ -t 0 ] && [ -t 1 ] && [ -t 2 ] && [ "$#" = 4 ] && [ "$4" = "--prompt-interactive=--server & 你好" ] || exit 1
trap '' HUP
SECONDS=0
i=0
while [ "$i" -lt 4000 ]; do echo 012345678901234567890123456789; i=$((i+1)); done
exec 3>> count
while [ ! -e commit ] && [ "$SECONDS" -lt 8 ]; do :; done
echo 1 >&3
while [ "$SECONDS" -lt 8 ]; do :; done
"#).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let cli = VerifiedCli::pin(exe.clone()).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let guard = thread::scope(|scope| {
            let request = || {
                barrier.wait();
                let permit = Permit::take()?;
                Some(
                    start(
                        SpawnCheck::Fixture(&ConfigRoot::current().unwrap()),
                        &cli,
                        dir.path(),
                        cli_args("abc-9", "--server & 你好").unwrap(),
                        permit,
                        Duration::from_secs(5),
                        &mut false,
                    )
                    .unwrap(),
                )
            };
            let first = scope.spawn(request);
            let second = scope.spawn(request);
            first
                .join()
                .unwrap()
                .xor(second.join().unwrap())
                .expect("exactly one client")
        });
        assert!(launch::is_delivery(guard.pid, view::seconds(guard.born)));
        commit_first_count(dir.path());
        let pid = guard.pid();
        guard.close();
        assert_eq!(fs::read(dir.path().join("count")).unwrap(), b"1\n");
        assert!(view::process(pid).is_none());
        assert!(Permit::take().is_some());
        let timed = start(
            SpawnCheck::Fixture(&ConfigRoot::current().unwrap()),
            &cli,
            dir.path(),
            cli_args("abc-9", "--server & 你好").unwrap(),
            Permit::take().unwrap(),
            Duration::from_millis(100),
            &mut false,
        )
        .unwrap();
        for _ in 0..100 {
            if timed.worker.as_ref().unwrap().is_finished() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(timed.worker.as_ref().unwrap().is_finished());
        assert!(!launch::is_delivery(timed.pid, view::seconds(timed.born)));
        assert!(start(
            SpawnCheck::Fixture(&ConfigRoot::current().unwrap()),
            &cli,
            &dir.path().join("absent"),
            vec![],
            Permit::take().unwrap(),
            Duration::from_secs(1),
            &mut false
        )
        .is_err());
        let immediate = dir.path().join("instant");
        fs::write(&immediate, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&immediate, fs::Permissions::from_mode(0o700)).unwrap();
        let cli = VerifiedCli::pin(immediate).unwrap();
        let mut instant_attempted = false;
        let instant = start(
            SpawnCheck::Fixture(&ConfigRoot::current().unwrap()),
            &cli,
            dir.path(),
            vec![],
            Permit::take().unwrap(),
            Duration::from_secs(1),
            &mut instant_attempted,
        );
        assert!(instant_attempted);
        match instant {
            Ok(guard) => {
                let pid = guard.pid;
                guard.close();
                assert!(view::process(pid).is_none());
            }
            Err(Outcome::Unknown) => (),
            Err(e) => panic!("unexpected immediate exit outcome {e:?}"),
        }
        assert!(ReapFixtures::returned());
        assert_eq!(*REAP_COUNTS.lock().unwrap(), before.map(|n| n + 3));
        assert!(Permit::take().is_some());
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn agy_p4_t13_ledger() {
    let base = tempfile::Builder::new()
        .prefix("agy-r6-root-")
        .tempdir_in("/private/tmp")
        .unwrap();
    let home = base.path().join("home");
    let tmp = base.path().join("tmp");
    for dir in [
        home.clone(),
        tmp.clone(),
        home.join(".config"),
        home.join(".cache"),
        home.join(".local/share"),
        home.join(".local/state"),
        home.join(".gemini/antigravity-cli"),
        home.join(".tuvis/events"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let exe = std::env::current_exe().unwrap();
    let mut cmd = std::process::Command::new(&exe);
    cmd.current_dir(&home)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("CFFIXED_USER_HOME", &home)
        .env("TUVIS_HOME", &home)
        .env("TMPDIR", &tmp)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("GEMINI_HOME", home.join(".gemini"))
        .env("ANTIGRAVITY_GEMINI_DIR", home.join(".gemini"))
        .args([
            "--exact",
            "services::antigravity_control::transport::agy_p4_t13_ledger_body",
            "--ignored",
            "--test-threads=1",
        ]);
    let status = cmd.status().unwrap();
    assert!(status.success(), "ledger isolated body failed: {status}");
}

#[cfg(all(test, target_os = "macos"))]
#[test]
#[ignore = "由 agy_p4_t13_ledger 在隔离影子 HOME 中启动"]
fn agy_p4_t13_ledger_body() {
    use crate::{
        database::{dao::antigravity_control::*, schema},
        monitor::antigravity::transcript,
        session::ProcessForm,
    };
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let _reap = ReapFixtures;
    let exe = dir.path().join("fixture");
    let write = || {
        fs::write(&exe, "#!/bin/bash\ntrap '' HUP\nSECONDS=0\nexec 3>> count\nwhile [ ! -e commit ] && [ \"$SECONDS\" -lt 8 ]; do :; done\necho 1 >&3\nwhile [ \"$SECONDS\" -lt 8 ]; do :; done\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    };
    write();
    let old = VerifiedCli::pin(exe.clone()).unwrap();
    fs::remove_file(&exe).unwrap();
    write();
    let cli = VerifiedCli::pin(exe).unwrap();
    let mut t = evidence::fixture_target();
    t.peer.cwd = dir.path().into();
    t.peer.root = "root".into();
    t.device = device_key("dev");
    (t.program, t.workspace) = identities(&cli, &t.peer.cwd).unwrap();
    let root =
        crate::services::antigravity_control::peer::ledger_fixture(dir.path(), "root", cli.stamp)
            .expect("ledger root fixture");
    let data_dir = root.dir.clone();
    t.peer = root.peer.clone();
    t.order = t.peer.service.born.saturating_add(10);
    let (scope, view, fingerprint) = binding(&t, "test", &[], false);
    let c = rusqlite::Connection::open(dir.path().join("ledger")).unwrap();
    schema::init(&c).unwrap();
    let a = NewAction {
        device: t.device.clone(),
        device_name: "test".into(),
        host: t.host.clone(),
        action: "a".into(),
        session: "card".into(),
        scope,
        view,
        kind: "send".into(),
        fingerprint,
        phase: "reserved".into(),
        created_ms: 1,
    };
    let fresh = reserve_direct(&c, &a, &t).unwrap().unwrap();
    let key = (t.device.as_str(), t.host.as_str(), "a");
    let file = data_dir.join("brain/root").join(transcript::LOG);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        "{\"step_index\":0,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"same\"}\n",
    )
    .unwrap();
    let mut job = LaunchJob {
        target: &t,
        session: "card",
        queue_only: false,
        body: "test",
        action: "a",
        receipt: receipt::Target {
            dir: &data_dir,
            root: "root",
            form: ProcessForm::Cli,
            scope: &a.scope,
            view: &a.view,
        },
    };
    let observe = || Observation {
        current: &t,
        order: t.order,
        connected: true,
        authorized: true,
        eligible: true,
    };
    let new_store = || {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        schema::init(&c).unwrap();
        c
    };
    let isolated = new_store();
    let claim = reserve_direct(&isolated, &a, &t).unwrap().unwrap();
    assert!(matches!(
        launch(&isolated, claim, &job, &cli, Permit::take(), observe),
        Err(Outcome::NotSent)
    ));
    let mut next = t.clone();
    next.order += 1;
    next.turn = "next".into();
    assert_eq!(
        binding(&next, "test", &[], true),
        binding(&t, "test", &[], true)
    );
    assert_ne!(binding(&next, "test", &[], true).2, a.fingerprint);
    assert_eq!(phase(&isolated, key).unwrap(), "notSent");
    let isolated = new_store();
    let claim = reserve_direct(&isolated, &a, &t).unwrap().unwrap();
    job.target = &next;
    assert!(matches!(
        dispatch(&isolated, claim, &job, &cli, Permit::take(), |effect| {
            evidence::fixture_effect(
                &next,
                Observation {
                    current: &next,
                    order: next.order,
                    ..observe()
                },
                effect,
            )
        }),
        Err(Outcome::NotSent)
    ));
    assert_eq!(phase(&isolated, key).unwrap(), "notSent");
    assert!(!dir.path().join("count").exists());
    job.target = &t;
    let mut next = next.clone();
    next.peer.view.born += 1;
    assert_eq!(binding(&next, "test", &[], false).0, a.scope);
    assert_ne!(binding(&next, "test", &[], false).1, a.view);
    let mut drift = t.clone();
    drift.peer.service.born += 1;
    for obs in [
        Observation {
            current: &drift,
            ..observe()
        },
        Observation {
            authorized: false,
            ..observe()
        },
        Observation {
            connected: false,
            ..observe()
        },
    ] {
        assert!(evidence::fixture_effect(&t, obs, || panic!("stale target")).is_err());
    }
    let isolated = new_store();
    let claim = reserve_direct(&isolated, &a, &t).unwrap().unwrap();
    assert!(matches!(
        dispatch(&isolated, claim, &job, &old, Permit::take(), |_| panic!()),
        Err(Outcome::NotSent)
    ));
    assert_eq!(phase(&c, key).unwrap(), "reserved");
    let count = dir.path().join("count");
    assert!(!count.exists());
    assert_eq!(phase(&isolated, key).unwrap(), "notSent");
    for busy in [true, false] {
        let isolated = new_store();
        let claim = reserve_direct(&isolated, &a, &t).unwrap().unwrap();
        let held = busy.then(|| Permit::take().unwrap());
        let missing = dir.path().join("missing");
        let mut invalid = LaunchJob {
            target: &t,
            body: "test",
            session: "card",
            action: "a",
            queue_only: false,
            receipt: receipt::Target {
                dir: &missing,
                root: "root",
                form: ProcessForm::Cli,
                scope: &a.scope,
                view: &a.view,
            },
        };
        if busy {
            invalid.receipt.dir = &data_dir
        }
        assert!(matches!(
            dispatch(
                &isolated,
                claim,
                &invalid,
                &cli,
                Permit::take(),
                |_| panic!()
            ),
            Err(Outcome::NotSent)
        ));
        drop(held);
        assert_eq!(phase(&isolated, key).unwrap(), "notSent");
    }
    let isolated = new_store();
    let claim = reserve_direct(&isolated, &a, &t).unwrap().unwrap();
    job.body = "changed";
    assert!(matches!(
        dispatch(&isolated, claim, &job, &cli, Permit::take(), |_| panic!()),
        Err(Outcome::NotSent)
    ));
    assert_eq!(phase(&isolated, key).unwrap(), "notSent");
    job.body = "test";
    // 不同库即使每个业务字段相同也不能交叉认领。
    let other = new_store();
    let claim = reserve_direct(&other, &a, &t).unwrap().unwrap();
    assert!(matches!(
        dispatch(&c, claim, &job, &cli, None, |_| panic!()),
        Err(Outcome::Unknown)
    ));
    assert_eq!(phase(&c, key).unwrap(), "reserved");
    assert!(
        matches!(reserve_direct(&c,&a,&t).unwrap(),Err(Reservation::Replay(p)) if p=="reserved")
    );
    let result = dispatch(&c, fresh, &job, &cli, Permit::take(), |effect| {
        assert_eq!(phase(&c, key).unwrap(), "dispatching");
        evidence::fixture_effect(&t, observe(), effect)
    });
    assert_eq!(phase(&c, key).unwrap(), "dispatching");
    {
        let guard = result.unwrap();
        commit_first_count(dir.path());
        assert_eq!(guard.finish(&c, &job, &[], || false), Ok(Outcome::Unknown));
        guard.close();
    }
    assert_eq!(
        receipt::reconcile(&c, key, &job.receipt, false, true, &[], || false).unwrap(),
        "unknown"
    );
    assert!(matches!(
        reserve_direct(&c,&a,&t).unwrap(),
        Err(Reservation::Replay(phase)) if phase=="unknown"
    ));
    assert_eq!(fs::read_to_string(&count).unwrap(), "1\n");
    for (index, obs) in [
        Observation {
            current: &drift,
            ..observe()
        },
        Observation {
            authorized: false,
            ..observe()
        },
        Observation {
            connected: false,
            ..observe()
        },
    ]
    .into_iter()
    .enumerate()
    {
        let db = dir.path().join(format!("interleave-{index}"));
        let c = rusqlite::Connection::open(&db).unwrap();
        schema::init(&c).unwrap();
        let reader = rusqlite::Connection::open(&db).unwrap();
        let fresh = reserve_direct(&c, &a, &t).unwrap().unwrap();
        let result = dispatch(&c, fresh, &job, &cli, Permit::take(), |effect| {
            assert_eq!(phase(&c, key).unwrap(), "dispatching");
            for observer in [&c, &reader] {
                assert_eq!(
                    receipt::reconcile(observer, key, &job.receipt, false, false, &[], || true)
                        .unwrap(),
                    "checking"
                );
                assert_eq!(phase(observer, key).unwrap(), "dispatching");
            }
            evidence::fixture_effect(&t, obs, effect)
        });
        assert!(matches!(result, Err(Outcome::NotSent)), "case {index}");
        assert_eq!(phase(&c, key).unwrap(), "notSent");
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM write_audit WHERE result='notSent'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        let mut another = NewAction {
            device: a.device.clone(),
            device_name: a.device_name.clone(),
            host: a.host.clone(),
            action: "next".into(),
            session: a.session.clone(),
            scope: a.scope.clone(),
            view: a.view.clone(),
            kind: a.kind.clone(),
            fingerprint: a.fingerprint.clone(),
            phase: a.phase.clone(),
            created_ms: 2,
        };
        assert_eq!(reserve(&c, &another).unwrap(), Reservation::Fresh);
        another.action = "third".into();
        assert_eq!(reserve(&c, &another).unwrap(), Reservation::Busy);
        assert_eq!(fs::read_to_string(&count).unwrap(), "1\n");
    }

    // 标记清理被数据库拒绝时必须回滚一次凭据删除，并保留重启核对能力。
    let failed = new_store();
    let claim = reserve_direct(&failed, &a, &t).unwrap().unwrap();
    assert!(
        receipt::begin_if(&failed, key, &job.receipt, true, |tx| claim
            .owns(tx, "reserved"))
        .unwrap()
    );
    failed
        .execute_batch(
            "CREATE TRIGGER suppress_clear BEFORE UPDATE OF reason ON agy_actions
        WHEN OLD.reason='awaitingSubmit' AND NEW.reason IS NULL BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert!(!claim.submitted(&failed).unwrap());
    assert_eq!(
        failed
            .query_row("SELECT count(*) FROM temp.agy_claims", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        receipt::reconcile(&failed, key, &job.receipt, false, true, &[], || panic!()).unwrap(),
        "checking"
    );
    assert_eq!(recover_interrupted(&failed, 99).unwrap(), 1);
    assert_eq!(phase(&failed, key).unwrap(), "unknown");

    // 正式独立关联命中才认定生效；释放的仍然只有当前客户端。
    let c = crate::remote::pairing::DeviceStore::memory();
    let fresh = c.with(|db| reserve_direct(db, &a, &t).unwrap().unwrap());
    let unlocked = || {
        let crate::remote::pairing::DeviceStore::Owned(mutex) = &c else {
            panic!()
        };
        assert!(mutex.try_lock().is_ok());
        true
    };
    let guard = dispatch(&c, fresh, &job, &cli, Permit::take(), |effect| {
        unlocked();
        evidence::fixture_effect(&t, observe(), effect)
    })
    .unwrap();
    let pid = guard.pid;
    wait_for_record(&count, b"1\n1\n");
    let row = r#"{"step_index":1,"type":"USER_INPUT","status":"DONE","content":"same"}"#;
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new().append(true).open(&file).unwrap(),
        "{row}"
    )
    .unwrap();
    let link = receipt::Link {
        owner: receipt::owner(key, &job.receipt),
        reference: digest("native", &["fixture"]),
        index: 1,
        row_digest: digest("row", &[row]),
    };
    assert_eq!(
        guard.finish(&c, &job, &[link], unlocked),
        Ok(Outcome::Applied)
    );
    guard.close();
    assert_eq!(fs::read(&count).unwrap(), b"1\n1\n");
    assert!(view::process(pid).is_none());
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn agy_p4_t13_direct_turn() {
    let t = evidence::fixture_target();
    let mut next = t.clone();
    next.turn = "next".into();
    assert_ne!(
        binding(&next, "text", &[], false).2,
        binding(&t, "text", &[], false).2
    );
    // 状态行普通刷新（order 前进）不是新回合：直发指纹与绑定保持不变，
    // 防止同一会话的普通状态更新被当成新动作或使旧请求失效。
    next = t.clone();
    next.order += 1;
    assert_eq!(
        binding(&next, "text", &[], false).2,
        binding(&t, "text", &[], false).2
    );
    // 真实回合变化（turn 改变）必须改变指纹。
    let mut new_turn = t.clone();
    new_turn.turn = "next".into();
    assert_ne!(
        binding(&new_turn, "text", &[], false).2,
        binding(&t, "text", &[], false).2
    );
}

#[cfg(all(test, target_os = "macos"))]
fn birth_fixture_args() -> Vec<String> {
    // 只传固定夹具正文，避免新建可执行脚本的装载延迟干扰出生回调。
    const SCRIPT: &str = "trap '' HUP\nSECONDS=0\necho 1 > ready || exit 73\nwhile [ \"$SECONDS\" -lt 8 ]; do :; done\n";
    ["--noprofile", "--norc", "-c", SCRIPT]
        .map(String::from)
        .into()
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn agy_p4_t13_birth_and_reaper_errors() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let _reap = ReapFixtures;
    let cli = VerifiedCli::pin("/bin/bash".into()).unwrap();
    let mut attempted = false;
    let mut pid = 0;
    let mut born = 0;
    let (events, rx) = mpsc::channel();
    let (resume, steps) = mpsc::channel();
    let result = start_with_birth(
        SpawnCheck::Fixture(&ConfigRoot::current().unwrap()),
        &cli,
        dir.path(),
        birth_fixture_args(),
        Permit::take().unwrap(),
        Duration::from_secs(1),
        &mut attempted,
        |child| {
            wait_for_birth_ready(&dir.path().join("ready"), child);
            pid = child.pid();
            born = view::process(pid).unwrap().born;
            child.fail_once(events, steps);
            None
        },
    );
    assert!(attempted && matches!(result, Err(Outcome::Unknown)));
    for event in ["wait", "kill"] {
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), event);
        assert!(Permit::take().is_none());
        assert!(launch::is_delivery(pid, view::seconds(born)));
        assert_eq!(
            launch::is_delivery(pid, view::seconds(born) + 1),
            event == "wait"
        );
        resume.send(()).unwrap();
    }
    for _ in 0..200 {
        if !BUSY.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(Permit::take().is_some());
    assert!(!launch::is_delivery(pid, view::seconds(born)));
    assert!(view::process(pid).is_none());
}

/// 纯测试端点。与真实消费端共用一次性归属、主机许可、水位和正式对账。
#[cfg(test)]
pub(crate) fn simulate(
    permit: Option<Permit>,
    store: &impl Store,
    fresh: Fresh,
    job: &LaunchJob<'_>,
    preflight: impl FnOnce() -> rusqlite::Result<bool>,
    accept: impl FnOnce(&Fresh) -> rusqlite::Result<Option<u64>>,
    invalid_reason: impl FnOnce() -> Option<String>,
    record: impl FnOnce(u64) -> Option<receipt::Link>,
    current: impl FnMut() -> bool,
) -> rusqlite::Result<()> {
    let t = job.target;
    let key = (t.device.as_str(), t.host.as_str(), job.action);
    let permit = permit.or_else(Permit::take);
    let not_sent =
        |fresh: Fresh, phase, reason: Option<&str>| abort_not_sent(store, fresh, phase, reason);
    match store.with_db(|c| send_hold_owned(c, t, job.action, job.receipt.scope, job.receipt.view))
    {
        Ok(true) => {}
        Ok(false) => return not_sent(fresh, "reserved", Some("ticket_stale")),
        Err(_) => return not_sent(fresh, "reserved", Some("ledger_unavailable")),
    }
    if permit.is_none() || !fresh.matches(job) || cli_args(&t.peer.root, job.body).is_none() {
        return not_sent(fresh, "reserved", None);
    }
    let begun = receipt::begin_if(store, key, &job.receipt, true, |tx| {
        fresh.owns(tx, "reserved")
    });
    match begun {
        Ok(true) => {}
        Ok(false) => return not_sent(fresh, "reserved", None),
        Err(error) => {
            let _ = abort_not_sent(store, fresh, "reserved", Some("watermark_failed"));
            return Err(error);
        }
    }
    // 尚未调用接受端，只有原 Fresh 仍拥有 awaitingSubmit 才能结算确定未发。
    // 存储错误仍上抛；一旦进入接受端，错误不再证明未发。
    match preflight() {
        Ok(true) => (),
        Ok(false) => return not_sent(fresh, "dispatching", None),
        Err(error) => {
            not_sent(fresh, "dispatching", None)?;
            return Err(error);
        }
    }
    let Some(index) = accept(&fresh)? else {
        let reason = invalid_reason();
        return not_sent(fresh, "dispatching", reason.as_deref());
    };
    // 专用影子回环在真实租约消费后断开，不生成合成回执或提前结清占位。
    #[cfg(all(
        debug_assertions,
        feature = "agy-r6-windows-flow",
        any(windows, target_os = "macos")
    ))]
    if store.with_db(|c| -> rusqlite::Result<bool> {
        if !c.table_exists(Some("temp"), "winflow_cut")? {
            return Ok(false);
        }
        let row = c.query_row(
            "DELETE FROM temp.winflow_cut WHERE device=?1 RETURNING device_row",
            [&t.device],
            |r| r.get(0),
        )?;
        let owner = view::process(std::process::id()).ok_or(rusqlite::Error::InvalidQuery)?;
        let proof = ledger::digest("shadow", &[&fresh.lease.generation]);
        let tx = c.unchecked_transaction()?;
        ledger::checked(fresh.lease.arm(&tx, &proof, owner.pid, owner.born)? as usize)?;
        tx.commit()?;
        ledger::checked(
            fresh
                .lease
                .consume(c, &proof, owner.born, &t.program, row)? as usize,
        )?;
        Ok(true)
    })? {
        // 消费已发生，保留原槽待恢复；不走未创建或合成正式记录分支。
        return Ok(());
    }
    // 内存接受端不创建外部进程，验收成功后结清其预占。
    store.with_db(|c| -> rusqlite::Result<()> {
        let tx = c.unchecked_transaction()?;
        ledger::checked(fresh.lease.complete(&tx, "notCreated", None, None, false)? as usize)?;
        tx.commit()
    })?;
    let link = record(index);
    if !fresh.submitted(store)? {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    receipt::reconcile(
        store,
        key,
        &job.receipt,
        false,
        true,
        link.as_slice(),
        current,
    )?;
    Ok(())
}

#[test]
fn agy_p4_t29_reap() {
    let a = ProcessKey { pid: 7, born: 21 };
    let b = ProcessKey { pid: 7, born: 22 };
    assert!(!may_reap(Some(a), b, false));
    assert!(!may_reap(Some(a), a, true));
    assert!(may_reap(Some(a), a, false));
    assert!(!may_reap(None, a, false));
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn agy_p4_t29_cancel_while_guard_alive() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let _reap = ReapFixtures;
    let exe = dir.path().join("fixture");
    fs::write(&exe,"#!/bin/bash\ntrap '' HUP\nSECONDS=0\necho 1 > ready\nwhile [ \"$SECONDS\" -lt 8 ]; do :; done\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let cli = VerifiedCli::pin(exe).unwrap();
    let permit = Permit::take().unwrap();
    permit.recovery.0.lock().unwrap().device = Some("one".into());
    let guard = start(
        SpawnCheck::Fixture(&ConfigRoot::current().unwrap()),
        &cli,
        dir.path(),
        vec![],
        permit,
        Duration::from_secs(10),
        &mut false,
    )
    .unwrap();
    wait_for_record(&dir.path().join("ready"), b"1\n");
    assert!(cancel_client(Some("other"), Duration::ZERO));
    assert!(Permit::take().is_none());
    assert!(!cancel_client(Some("one"), Duration::ZERO));
    assert!(cancel_client(None, Duration::from_secs(3)));
    assert!(view::process(guard.pid).is_none());
    assert!(Permit::take().is_some());
    drop(guard);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn agy_p4_t29_r1_birth_failure_signals_responsible_worker() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let _reap = ReapFixtures;
    let cli = VerifiedCli::pin("/bin/bash".into()).unwrap();
    let permit = Permit::take().unwrap();
    let pending = PendingRecovery(permit.recovery.clone());
    let result = start_with_birth(
        SpawnCheck::Fixture(&ConfigRoot::current().unwrap()),
        &cli,
        dir.path(),
        birth_fixture_args(),
        permit,
        Duration::from_secs(30),
        &mut false,
        |child| {
            wait_for_birth_ready(&dir.path().join("ready"), child);
            None
        },
    );
    assert!(matches!(result, Err(Outcome::Unknown)));
    assert!(pending.wait(Duration::from_secs(2)));
}

#[cfg(test)]
mod r2_lifecycle_tests {
    use super::*;

    #[test]
    fn agy_r2_t17_launch_gate_is_reentrant_and_serializes_threads() {
        // 同线程可重入（复核路径清票不自锁）；跨线程严格串行（撤权与最终启动互斥）。
        let outer = lock_launch_gate();
        let inner = lock_launch_gate();
        drop(inner);
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        let worker = thread::spawn(move || {
            let _gate = lock_launch_gate();
            flag.store(true, Ordering::Release);
        });
        thread::sleep(Duration::from_millis(50));
        assert!(
            !done.load(Ordering::Acquire),
            "other thread must wait for gate"
        );
        drop(outer);
        worker.join().unwrap();
        assert!(done.load(Ordering::Acquire));
    }

    #[test]
    fn agy_r2_t19_single_client_permit_is_exclusive() {
        // 与其它客户端夹具共用测试互斥锁，避免并行争用全局许可。
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 单台主机同一时间最多一个临时发送客户端：许可唯一，释放后可再次取得。
        let first = Permit::take().expect("first permit");
        assert!(Permit::take().is_none(), "second client must be refused");
        drop(first);
        let again = Permit::take().expect("permit returns after release");
        drop(again);
    }

    #[test]
    fn agy_r2_t19_delivery_process_is_excluded_from_cards() {
        // 自有临时客户端登记为 delivery，不产生业务会话卡片。
        let guard = crate::adapter::antigravity::launch::register_delivery(43210, 1234);
        assert!(crate::adapter::antigravity::launch::is_delivery(
            43210, 1234
        ));
        assert!(!crate::adapter::antigravity::launch::is_delivery(
            43211, 1234
        ));
        drop(guard);
        assert!(!crate::adapter::antigravity::launch::is_delivery(
            43210, 1234
        ));
    }
}
