//! 一次性子角色。固定命令行只识别角色，匿名管道传入一次受签发约束的请求。
//! 原应用仍持 Fresh；子角色只消费当前租约，创建和等待都由它独占。
#[cfg(target_os = "macos")]
use super::macos::Prepared;
#[cfg(windows)]
use super::windows::Prepared;
use super::*;
use crate::database::{connection::app_data_home, dao::antigravity_control::client::Lease};
use crate::services::antigravity_control::trace::{Outcome as TraceOutcome, Trace};
use crate::services::antigravity_quota::{program_stamp, ProgramStamp};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use std::{
    fs::File,
    io::{self, BufRead, Read, Write},
    process::{ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
    time::Instant,
};
mod check;
mod observe;
use observe::Observer;
mod role;
pub(crate) use observe::restore_observer;

const ROLE: &str = "--tuvis-agy-client-owner-v1";
const TOTAL: Duration = Duration::from_secs(30);
const RESERVE: Duration = Duration::from_secs(5);

fn gate_file(create: bool) -> Option<File> {
    let base = app_data_home().join(".tuvis");
    view::check_dir(&base, false).ok()?;
    let path = base.join("agy-client.lock");
    if create && !path.exists() {
        let mut options = File::options();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Err(e) = options.open(&path) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return None;
            }
        }
    }
    let file = view::open_regular(&path, false).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata().ok()?;
        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return None;
        }
    }
    Some(file)
}
fn database() -> Option<Connection> {
    let db = app_data_home().join(".tuvis/tuvis.db");
    let c = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    c.busy_timeout(Duration::ZERO).ok()?;
    Some(c)
}
pub(crate) fn recovery_gate() -> rusqlite::Result<File> {
    let file = gate_file(true).ok_or(rusqlite::Error::InvalidPath("agy-client.lock".into()))?;
    file.try_lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(file)
}
pub(super) struct Guard(Arc<File>);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
pub(super) fn enter() -> Option<Guard> {
    let slot = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let file = slot
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .gate
        .clone()?;
    // 只与消费事务和一次 OS 创建互斥；监督者绝不在此锁内等回包或等退出。
    if file.lock().is_err() {
        slot.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .control
            .take();
        return None;
    }
    Some(Guard(file))
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    lease: Lease,
    device_row: i64,
    endpoint: std::net::SocketAddr,
    #[cfg(windows)]
    workspace_object: String,
    parent: u32,
    parent_birth: u64,
    challenge: [u8; 32],
    gate: ProgramStamp,
    config: String,
    window: (u32, u64),
    service: (u32, u64),
    lock: ProgramStamp,
    program: [u8; 32],
    workspace: [u8; 32],
    installed: ProgramStamp,
    root: String,
    body: String,
    pins: check::Pins,
    expires_ms: u64,
}
struct ChildOwner(std::process::Child);
impl Drop for ChildOwner {
    fn drop(&mut self) {
        // 尚未批准的角色随 stdin 关闭退出；已批准的角色须自行确认原句柄退出。
        let _ = self.0.stdin.take();
        if self.0.try_wait().ok().flatten().is_none() {
            #[cfg(unix)]
            {
                let pid = self.0.id() as i32;
                let _ = thread::Builder::new()
                    .name("agy-owner-wait".into())
                    .spawn(move || {
                        let mut status = 0;
                        while unsafe { libc::waitpid(pid, &mut status, 0) } < 0
                            && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
                        {
                        }
                    });
            }
        }
    }
}
pub(crate) struct PreparedOwner {
    child: ChildOwner,
    control: Option<ChildStdin>,
    feedback: mpsc::Receiver<String>,
    gate: Arc<File>,
    proof: String,
    birth: u64,
    capture: super::super::metrics::Capture,
}
pub(crate) fn prepare_supervisor(
    fresh: &Fresh,
    job: &LaunchJob<'_>,
    cli: &VerifiedCli,
    expiry: Option<Instant>,
    row: Option<i64>,
) -> Option<PreparedOwner> {
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    crate::r6_harness::flow::observe_prepare();
    if !cfg!(debug_assertions) || !fresh.matches(job) || job.body.len() > 32768 {
        return None;
    }
    let t = job.target;
    let gate = Arc::new(gate_file(false)?);
    let root = delivery_root(job).ok()?;
    let me = view::process(std::process::id())?;
    let expires_ms = check::tick_ms()?
        .checked_add(expiry?.checked_duration_since(Instant::now())?.as_millis() as u64)?
        .checked_sub(20)?;
    let pins = check::pins((t.peer.view.pid, t.peer.view.born), &t.peer.root, root)?;
    let req = Request {
        device_row: row?,
        endpoint: t.peer.binding.addr,
        #[cfg(windows)]
        workspace_object: t.peer.binding.workspace_id?.workspace_fingerprint()?,
        pins,
        expires_ms,
        lease: fresh.lease.clone(),
        parent: me.pid,
        parent_birth: me.born,
        challenge: rand::random(),
        gate: program_stamp(&gate).ok()?,
        config: root.fingerprint()?,
        window: (t.peer.view.pid, t.peer.view.born),
        service: (t.peer.service.pid, t.peer.service.born),
        lock: t.peer.binding.service_lock?,
        program: t.program,
        workspace: t.workspace,
        installed: cli.stamp,
        root: t.peer.root.clone(),
        body: job.body.into(),
    };
    let raw = serde_json::to_string(&req).ok()?;
    let proof = ledger::digest("client-proof", &[&raw]);
    let mut cmd = Command::new(std::env::current_exe().ok()?);
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if crate::r6_harness::active() {
        if !crate::r6_harness::flow::client_allowed()
            && !crate::r6_harness::browser::whole::allowed(&t.peer.root, job.body)
            && !crate::r6_harness::client::prepare_only(job.action, &t.peer.root, job.body)
        {
            return None;
        }
        cmd.args([
            "--exact",
            "shadow_supervisor",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]);
    } else {
        cmd.arg(ROLE);
    }
    #[cfg(not(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")))]
    cmd.arg(ROLE);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child = ChildOwner(
        cmd.current_dir(&t.peer.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?,
    );
    let mut control = child.0.stdin.take()?;
    let output = child.0.stdout.take()?;
    let (tx, feedback) = mpsc::channel::<String>();
    thread::Builder::new()
        .name("agy-owner-reply".into())
        .spawn(move || {
            for line in io::BufReader::new(output.take(1024))
                .lines()
                .map_while(Result::ok)
            {
                if let Some((_, v)) = line.split_once("@agy:") {
                    if tx.send(v.into()).is_err() {
                        break;
                    }
                }
            }
        })
        .ok()?;
    let (write_tx, write_rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("agy-owner-prepare".into())
        .spawn(move || {
            if writeln!(control, "{raw}").is_ok() {
                let _ = write_tx.send(control);
            }
        })
        .ok()?;
    let left = || deadline.saturating_duration_since(Instant::now());
    let sent = write_rx.recv_timeout(left()).ok();
    if sent.is_none() || feedback.recv_timeout(left()).ok().as_deref() != Some("ready") {
        // 只持有新建的监督角色 Child，尚未给出任何消费许可。关闭未读管道两端。
        if matches!(child.0.try_wait(), Ok(None)) {
            let _ = child.0.kill();
        }
        return None;
    }
    let control = sent?;
    let owner = view::process(child.0.id())?;
    if owner.exe != me.exe || owner.born <= me.born {
        return None;
    }
    let capture = super::super::metrics::Capture::new([req.window, req.service]);
    Some(PreparedOwner {
        child,
        control: Some(control),
        feedback,
        gate,
        proof,
        birth: owner.born,
        capture,
    })
}

impl PreparedOwner {
    pub(super) fn arm(&self, tx: &Transaction<'_>, fresh: &Fresh) -> rusqlite::Result<bool> {
        fresh
            .lease
            .arm(tx, &self.proof, self.child.0.id(), self.birth)
    }
    pub(super) fn authorize(&mut self, permit: &Permit, job: &LaunchJob<'_>) -> bool {
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        if crate::r6_harness::active()
            && !crate::r6_harness::flow::client_allowed()
            && !crate::r6_harness::browser::whole::allowed(&job.target.peer.root, job.body)
        {
            return false;
        }
        let Ok(mut active) = permit.recovery.0.lock() else {
            return false;
        };
        if active.cancelled {
            return false;
        }
        active.device = Some(job.target.device.clone());
        active.root_key = Some(hold_key(job.target));
        active.listener = Some(job.target.listener);
        active.session = Some(job.session.into());
        active.gate = Some(self.gate.clone());
        active.control = self.control.take();
        true
    }
}
pub fn dispatch_supervisor() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next()?;
    if first != ROLE {
        let reserved = |arg: std::ffi::OsString| {
            arg.to_string_lossy()
                .starts_with("--tuvis-agy-client-owner")
        };
        return (reserved(first) || args.any(reserved)).then_some(64);
    }
    if args.next().is_some() || !cfg!(debug_assertions) {
        return Some(64);
    }
    Some(role::run(false))
}
#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
pub fn shadow_owner() -> i32 {
    role::run(true)
}

impl PreparedOwner {
    pub(super) fn activate(
        self,
        lease: Lease,
        permit: Permit,
        attempted: &mut bool,
    ) -> SpawnResult {
        let before = Instant::now();
        let sent = {
            let mut active = permit.recovery.0.lock().map_err(|_| Outcome::NotSent)?;
            active
                .control
                .as_mut()
                .is_some_and(|p| p.write_all(&[1]).is_ok())
        };
        if !sent {
            return Err(Outcome::NotSent);
        }
        *attempted = true;
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        crate::r6_harness::client::sent();
        let reply = self.feedback.recv_timeout(Duration::from_secs(5)).ok();
        if reply.is_none() {
            // 管道丢失不证明未发。先封住消费端，随后只接受同代未消费或明确未创建的持久证明。
            let db = database();
            let _gate = lock_launch_gate();
            permit
                .recovery
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .control
                .take();
            #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
            if crate::r6_harness::client::mode() == "ready-query" {
                let c = db.as_ref().unwrap();
                c.execute_batch("CREATE TEMP TABLE agy_client_lease(dummy INTEGER)")
                    .unwrap();
            }
            if db
                .and_then(|c| {
                    let result = ledger::client::current(&c);
                    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
                    if crate::r6_harness::client::mode() == "ready-query" {
                        assert!(result.is_err());
                        println!("R6|first.query.failed");
                    }
                    result.ok().flatten()
                })
                .is_some_and(|(current, _, _, safe)| safe && current.generation == lease.generation)
            {
                *attempted = false;
                return Err(Outcome::NotSent);
            }
        }
        if reply.as_deref() == Some("declined") {
            *attempted = false;
            return Err(Outcome::NotSent);
        }
        let identity = reply.as_deref().and_then(|msg| {
            let mut words = msg.strip_prefix("running ")?.split_ascii_whitespace();
            Some((
                words.next()?.parse::<u32>().ok()?,
                words.next()?.parse::<u64>().ok()?,
                words.next()?.parse::<u64>().ok()?,
            ))
        });
        let (pid, born, tick) = identity.unwrap_or((0, 0, 0));
        let t0 = check::tick_ms()
            .and_then(|now| now.checked_sub(tick))
            .and_then(|ms| Instant::now().checked_sub(Duration::from_millis(ms.saturating_add(1))))
            .unwrap_or(before)
            .max(before);
        let (stop, rx) = mpsc::channel();
        let exit_at: Arc<Mutex<Option<Instant>>> = Default::default();
        let verdict = Arc::new(Mutex::new(None));
        let capture = self.capture;
        let (exit_out, verdict_out, record) = (exit_at.clone(), verdict.clone(), capture.clone());
        let independent = Arc::new(Mutex::new(None));
        let observed = independent.clone();
        let trace = Trace::current();
        let mut child = self.child;
        let recovery = permit.recovery.clone();
        {
            let mut active = recovery.0.lock().unwrap_or_else(|e| e.into_inner());
            active.stop = Some(stop.clone());
            if active.cancelled {
                let _ = stop.send(());
            }
        }
        let mut tracking = Observer::new(pid, born);
        let registration = observe::registration(pid, born);
        #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
        if crate::r6_harness::client::mode() == "lost" && tracking.is_some() {
            std::fs::write(app_data_home().join("observer.ready"), []).unwrap();
        }
        let worker = thread::Builder::new()
            .name("agy-client-watch".into())
            .spawn(move || {
                let _registration = registration;
                let _permit = permit;
                let mut stop_sent = false;
                let mut db = database();
                let mut late = false;
                loop {
                    if !stop_sent && rx.try_recv().is_ok() {
                        stop_sent = true;
                        recovery
                            .0
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .control
                            .take();
                    }
                    if db.is_none() {
                        db = database()
                    }
                    if let Some(c) = db.as_ref() {
                        if let Ok(Some((kind, elapsed, rss, requested))) = lease.verdict(c) {
                            let s = trace.begin("D3.01");
                            if requested {
                                s.ok()
                            } else {
                                s.end(TraceOutcome::Ok, "reclaimed")
                            }
                            trace.begin("D3.02").ok();
                            if let Some(ms) = elapsed {
                                let at = t0 + Duration::from_millis(ms);
                                let natural = kind == "natural";
                                if natural {
                                    *exit_out.lock().unwrap() = Some(at)
                                }
                                record.exit(at, Some(ms), rss);
                                *verdict_out.lock().unwrap() = Some((at, natural));
                            } else if kind == "exitObserved" {
                                let at = Instant::now();
                                *observed.lock().unwrap() = Some(at);
                                record.exit(at, None, rss);
                            }
                            drop(_registration);
                            drop(_permit);
                            trace.begin("D3.03").end(TraceOutcome::Ok, "reclaimed");
                            break;
                        }
                        if child.0.try_wait().ok().flatten().is_some() {
                            recovery
                                .0
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .control
                                .take();
                            if let Some(w) = tracking.as_mut() {
                                if w.exited() {
                                    observe::finish(c, &lease);
                                }
                            }
                            if let Ok(Some((current, _, _, true))) = ledger::client::current(c) {
                                if current.generation == lease.generation
                                    && lease.reconcile_owner_exited(c).unwrap_or(false)
                                {
                                    break;
                                }
                            }
                        }
                    }
                    if !late && t0.elapsed() >= TOTAL {
                        late = true;
                        trace
                            .begin("D3.02")
                            .end(TraceOutcome::Unknown, "spawn_uncertain");
                        log::warn!("Antigravity 临时客户端超过整体预算，保留原代占位并只读跟踪");
                    }
                    thread::sleep(Duration::from_millis(if late { 250 } else { 10 }));
                }
            })
            .map_err(|_| Outcome::Unknown)?;
        if born == 0 {
            return Err(Outcome::Unknown);
        }
        Ok(DeliveryGuard {
            owner: None,
            #[cfg(test)]
            pid,
            born,
            stop,
            worker: Some(worker),
            exit_at,
            started_at: t0,
            verdict,
            capture: Some(capture),
            independent,
        })
    }
}
