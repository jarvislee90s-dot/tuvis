//! 仅在原生条件提交端内创建交互客户端。首句对本机进程参数读取者可见。
//! 当前无正式资格，不得用启动后的观察补足原子性或传递敏感内容。
use super::{
    evidence::{self, Observation, Target},
    receipt::{self, Outcome},
    Operation,
};
#[cfg(target_os = "macos")]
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

// 同一桌面主机进程跨监听代际共用，直到回收线程释放登记才归还。
static BUSY: AtomicBool = AtomicBool::new(false);
#[cfg(all(test, target_os = "macos"))]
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
    listener: Option<u64>,
    device: Option<String>,
    stop: Option<mpsc::Sender<()>>,
    cancelled: bool,
    done: bool,
}
type RecoverySlot = std::sync::Arc<(std::sync::Mutex<Recovery>, std::sync::Condvar)>;
static ACTIVE: std::sync::Mutex<Option<RecoverySlot>> = std::sync::Mutex::new(None);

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

#[must_use]
pub(crate) struct DeliveryGuard {
    owner: Option<String>,
    pid: u32,
    born: u64,
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}
impl DeliveryGuard {
    /// 仅在数据库锁外收尾。超预算仍由后台持有子进程、登记及许可。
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
}

pub(crate) struct LaunchJob<'a> {
    pub target: &'a Target,
    pub session: &'a str,
    pub queue_only: bool,
    pub body: &'a str,
    pub action: &'a str,
    pub receipt: receipt::Target<'a>,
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
    let payload = if queue_only {
        digest("text", &[body, "queue"])
    } else {
        digest("text", &[body, "direct", &t.turn, &t.order.to_string()])
    };
    let fingerprint =
        request_fingerprint(&t.device, &t.host, &scope, &view, "send", &payload, objects);
    (scope, view, fingerprint)
}

use crate::database::dao::antigravity_control::{self as ledger, NewAction, Reservation};
use receipt::Store;

/// 仅 Fresh 可取得一次派发权。不借连接，不从重放结果恢复。
#[must_use]
pub(crate) struct Fresh {
    target: Target,
    session: String,
    action: String,
    fingerprint: String,
    created: i64,
    nonce: [u8; 32],
    execution: String,
    objects: Vec<String>,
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
    ledger::checked(tx.execute(
        "INSERT INTO agy_delivery_identity(device,host,action,physical,tool_epoch)
        VALUES(?1,?2,?3,?4,?5)",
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
    fn not_sent_with_reason(self, store: &impl Store, from: &str, reason: Option<&str>) -> Outcome {
        let result = store.with_db(|c| -> rusqlite::Result<bool> {
            let tx =
                rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
            let key = (
                self.target.device.as_str(),
                self.target.host.as_str(),
                self.action.as_str(),
            );
            if !self.owns(&tx, from)?
                || self.release(&tx)? != 1
                || !ledger::settle_with_reason(&tx, key, from, "notSent", None, reason)?
            {
                return Ok(false);
            }
            tx.commit()?;
            Ok(true)
        });
        if matches!(result, Ok(true)) {
            Outcome::NotSent
        } else {
            Outcome::Unknown
        }
    }
}

pub(crate) fn launch<'a>(
    store: &impl Store,
    fresh: Fresh,
    job: &LaunchJob<'_>,
    cli: &VerifiedCli,
    permit: Option<Permit>,
    observe: impl FnOnce() -> Observation<'a>,
) -> Result<DeliveryGuard, Outcome> {
    if !fresh.matches(job) {
        return Err(fresh.not_sent(store, "reserved"));
    }
    if evidence::blocked(job.target.launch, job.target.op).is_some() {
        return Err(fresh.not_sent(store, "reserved"));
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
        Err(fresh.not_sent(store, "reserved"))
    }
}

#[cfg(target_os = "macos")]
type SpawnResult = Result<DeliveryGuard, Outcome>;

#[cfg(target_os = "macos")]
fn dispatch(
    store: &impl Store,
    fresh: Fresh,
    job: &LaunchJob<'_>,
    cli: &VerifiedCli,
    permit: Option<Permit>,
    submit: impl FnOnce(&mut dyn FnMut() -> SpawnResult) -> Result<SpawnResult, evidence::Blocked>,
) -> SpawnResult {
    if !fresh.matches(job) {
        return Err(fresh.not_sent(store, "reserved"));
    }
    let t = job.target;

    let key = (t.device.as_str(), t.host.as_str(), job.action);
    let (Some(args), Some(permit)) = (cli_args(&t.peer.root, job.body), permit) else {
        return Err(fresh.not_sent(store, "reserved"));
    };
    if identities(cli, &t.peer.cwd) != Some((t.program, t.workspace))
        || !matches!(
            receipt::begin_if(store, key, &job.receipt, true, |tx| fresh
                .owns(tx, "reserved")),
            Ok(true)
        )
    {
        return Err(fresh.not_sent(store, "reserved"));
    }
    {
        let mut active = permit.recovery.0.lock().unwrap_or_else(|e| e.into_inner());
        active.device = Some(t.device.clone());
        active.listener = Some(t.listener);
    }
    let mut resources = Some((args, permit));
    let mut attempted = false;
    let result = submit(&mut || {
        let (args, permit) = resources.take().ok_or(Outcome::Unknown)?;
        if identities(cli, &t.peer.cwd) != Some((t.program, t.workspace)) {
            return Err(Outcome::NotSent);
        }
        let mut guard = start(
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
        return Err(fresh.not_sent(store, "dispatching"));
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
#[cfg(target_os = "macos")]
fn start(
    cli: &VerifiedCli,
    cwd: &std::path::Path,
    args: Vec<String>,
    permit: Permit,
    limit: Duration,
    attempted: &mut bool,
) -> Result<DeliveryGuard, Outcome> {
    start_with_birth(cli, cwd, args, permit, limit, attempted, |child| {
        view::process(child.pid()).map(|p| p.born)
    })
}

#[cfg(target_os = "macos")]
fn start_with_birth(
    cli: &VerifiedCli,
    cwd: &std::path::Path,
    args: Vec<String>,
    permit: Permit,
    limit: Duration,
    attempted: &mut bool,
    birth: impl FnOnce(&mut macos::Client) -> Option<u64>,
) -> Result<DeliveryGuard, Outcome> {
    let mut cmd = std::process::Command::new(&cli.path);
    cmd.current_dir(cwd).args(args);
    // 先保证有回收线程，再创建子进程。即使读取出生失败也只在后台等待。
    struct Owned {
        client: macos::Client,
        _permit: Permit,
    }
    let (stop, rx) = mpsc::channel();
    {
        let mut active = permit.recovery.0.lock().map_err(|_| Outcome::NotSent)?;
        if active.cancelled {
            return Err(Outcome::NotSent);
        }
        active.stop = Some(stop.clone());
    }
    let (handoff, owned) = mpsc::channel::<Owned>();
    let worker = thread::Builder::new()
        .spawn(move || {
            let Ok(mut owned) = owned.recv() else { return };
            #[cfg(test)]
            {
                REAP_COUNTS.lock().unwrap()[1] += 1;
            }
            let deadline = std::time::Instant::now() + limit;
            while std::time::Instant::now() < deadline && owned.client.pump() {
                if !matches!(
                    rx.recv_timeout(Duration::from_millis(5)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            }
            drop(owned.client);
            #[cfg(test)]
            {
                REAP_COUNTS.lock().unwrap()[2] += 1;
            }
        })
        .map_err(|_| Outcome::NotSent)?;
    let ((mut client, pid, born), registration) = launch::spawn_delivery(|| {
        if !cli.still_current() {
            return Err(Outcome::NotSent);
        }
        let mut client = macos::Client::spawn(cmd).map_err(|_| Outcome::NotSent)?;
        *attempted = true;
        #[cfg(test)]
        {
            REAP_COUNTS.lock().unwrap()[0] += 1;
        }
        let pid = client.pid();
        let born = birth(&mut client);
        Ok(((client, pid, born), pid, born.map(view::seconds)))
    })?;
    client.register(registration, born);
    handoff
        .send(Owned {
            client,
            _permit: permit,
        })
        .map_err(|_| Outcome::Unknown)?;
    let Some(born) = born else {
        let _ = stop.send(());
        return Err(Outcome::Unknown);
    };
    Ok(DeliveryGuard {
        owner: None,
        pid,
        born,
        stop,
        worker: Some(worker),
    })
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
        let pid = guard.pid;
        guard.close();
        assert_eq!(fs::read(dir.path().join("count")).unwrap(), b"1\n");
        assert!(view::process(pid).is_none());
        assert!(Permit::take().is_some());
        let timed = start(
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
    let file = dir.path().join("brain/root").join(transcript::LOG);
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
            dir: dir.path(),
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
            invalid.receipt.dir = dir.path()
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
    next = t.clone();
    next.order += 1;
    assert_ne!(
        binding(&next, "text", &[], false).2,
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
    let not_sent = |fresh: Fresh, phase, reason: Option<&str>| {
        if fresh.not_sent_with_reason(store, phase, reason) == Outcome::NotSent {
            Ok(())
        } else {
            Err(rusqlite::Error::QueryReturnedNoRows)
        }
    };
    if permit.is_none()
        || !fresh.matches(job)
        || cli_args(&t.peer.root, job.body).is_none()
        || !receipt::begin_if(store, key, &job.receipt, true, |tx| {
            fresh.owns(tx, "reserved")
        })?
    {
        return not_sent(fresh, "reserved", None);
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
