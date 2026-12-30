//! Windows ordinary Stop 的单次授权域。持久键只含稳定宿主、线程、回合；
//! 设备、路由、进程、窗口和请求票只属于写前证据，不能开启第二次尝试。
//! 不透明 worker 所有权不序列化；数据库只能读出状态，不能恢复派发权。
//! 调用方仅通过 ActionStore 的短事务门调用，不在事务/锁内等 IPC/COM 或读文件。
#![allow(dead_code)] // T3 只交付账本/reader 原语；T4 才接生产 HTTP。
use crate::database::schema::verify_windows_stop_attempt_schema;
use crate::remote::codex_native_queue_reader::protocol::{
    is_lower_hex, is_lower_uuid, Expected, StopPreProof, StopProof, StopTerminal,
};
use crate::remote::codex_native_queue_reader::reader_client::{FreshStopPreProof, FreshStopProof};
use crate::services::codex_desktop_ipc::types::new_uuid;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

/// 这里只返回有限错误码，禁止把本机路径/SQL/正文作为 HTTP 错误或日志输出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    Unavailable,
    InvalidEvidence,
    TargetMismatch,
    Stale,
    Held,
    NotEligible,
}
type Result<T> = std::result::Result<T, Refusal>;
impl From<rusqlite::Error> for Refusal {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

const HOLD: &str = "windows_stop_review";
const RECORD_COLS:&str="host_id,thread_id,turn_id,attempt_id,pause_token,route,phase,revision,scope_json,pre_watermark_json,dispatcher_json,dispatch_done,terminal_json,reason_code";
const MAX_PRIVATE_JSON: usize = 48 * 1024;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub host_id: String,
    pub session_id: String,
    pub thread_id: String,
    pub turn_id: String,
}
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StopTarget(<private>)")
    }
}
impl Target {
    fn valid(&self) -> bool {
        is_lower_hex(&self.host_id, 32)
            && is_lower_uuid(&self.thread_id)
            && self.thread_id == self.session_id
            && bounded(&self.turn_id, 256)
    }
}
fn bounded(s: &str, n: usize) -> bool {
    !s.is_empty() && s.len() <= n && s.trim() == s && !s.chars().any(char::is_control)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum EvidenceRoute {
    Ipc {
        connection_epoch: u64,
        owner_epoch: u64,
        owner_generation: u64,
        write_generation: u64,
        policy_version: u64,
    },
    NarrowUiStop {
        pid: u32,
        creation: u64,
        login_session: u32,
        authentication_id: u64,
        hwnd: u64,
        package: String,
        culture: i32,
        element_path: Vec<Vec<i32>>,
    },
}
impl EvidenceRoute {
    fn name(&self) -> &'static str {
        match self {
            Self::Ipc { .. } => "ipc",
            Self::NarrowUiStop { .. } => "narrow_ui_stop",
        }
    }
    fn valid(&self) -> bool {
        match self {
            Self::Ipc {
                connection_epoch,
                owner_epoch,
                owner_generation,
                write_generation,
                policy_version,
            } => {
                *connection_epoch > 0
                    && connection_epoch == owner_epoch
                    && *owner_generation > 0
                    && *write_generation > 0
                    && *policy_version > 0
            }
            Self::NarrowUiStop {
                pid,
                creation,
                login_session,
                authentication_id,
                hwnd,
                package,
                culture,
                element_path,
            } => {
                *pid > 0
                    && *creation > 0
                    && *login_session > 0
                    && *authentication_id > 0
                    && *hwnd > 0
                    && bounded(package, 512)
                    && *culture > 0
                    && (2..=49).contains(&element_path.len())
                    && element_path.iter().all(|p| !p.is_empty() && p.len() <= 256)
            }
        }
    }
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Dispatcher {
    pid: u32,
    process_created: u64,
    boot_id: String,
    permit_generation: u64,
}
impl Dispatcher {
    fn valid(&self) -> bool {
        self.pid > 0
            && self.process_created > 0
            && is_lower_hex(&self.boot_id, 16)
            && self.permit_generation > 0
    }
}
#[derive(Clone)]
pub(crate) struct Frozen {
    pub target: Target,
    pub route: EvidenceRoute,
    pub expected: Expected,
    pub pre: StopPreProof,
    pub dispatcher: Dispatcher,
}
impl Frozen {
    fn valid(&self) -> bool {
        self.target.valid()
            && self.dispatcher.valid()
            && self.route.valid()
            && self.expected.session_meta.id == self.target.thread_id
            && self.pre.eligible(&self.expected, &self.target.turn_id)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    v: u8,
    data: T,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope<T, U, V> {
    target: T,
    route: U,
    expected: V,
}
fn pack<T: Serialize>(t: &T) -> Result<String> {
    let s =
        serde_json::to_string(&Envelope { v: 1, data: t }).map_err(|_| Refusal::InvalidEvidence)?;
    if s.len() > MAX_PRIVATE_JSON {
        return Err(Refusal::InvalidEvidence);
    }
    Ok(s)
}
fn unpack<T: DeserializeOwned>(s: &str) -> Result<T> {
    if s.len() > MAX_PRIVATE_JSON {
        return Err(Refusal::InvalidEvidence);
    }
    let w: Envelope<T> = serde_json::from_str(s).map_err(|_| Refusal::InvalidEvidence)?;
    if w.v != 1 {
        return Err(Refusal::InvalidEvidence);
    }
    Ok(w.data)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Claimed,
    Accepted,
    Uncertain,
    Interrupted,
    TerminalVerified,
    Resumed,
}
impl Phase {
    fn from_db(s: &str) -> Result<Self> {
        match s {
            "claimed" => Ok(Self::Claimed),
            "accepted" => Ok(Self::Accepted),
            "uncertain" => Ok(Self::Uncertain),
            "interrupted" => Ok(Self::Interrupted),
            "terminal_verified" => Ok(Self::TerminalVerified),
            "resumed" => Ok(Self::Resumed),
            _ => Err(Refusal::InvalidEvidence),
        }
    }
    fn db(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::Accepted => "accepted",
            Self::Uncertain => "uncertain",
            Self::Interrupted => "interrupted",
            Self::TerminalVerified => "terminal_verified",
            Self::Resumed => "resumed",
        }
    }
    fn terminal(self) -> bool {
        matches!(self, Self::Interrupted | Self::TerminalVerified)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttemptRef {
    pub target: Target,
    pub attempt_id: String,
    pub revision: i64,
}
pub(crate) struct Attempt {
    reference: AttemptRef,
    phase: Phase,
    dispatch_done: bool,
    frozen: Frozen,
    reason_code: String,
    pause_token: String,
    terminal: Option<StopProof>,
}
/// The observation and the explicit resume are distinct reads of a loaded revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReadPurpose {
    ObserveTerminal,
    Resume,
}

/// Only a loaded attempt can mint this request. No request or proof deserialization;
/// a resume request cannot be manufactured from a pre-terminal snapshot.
pub(crate) struct StopReadRequest {
    reference: AttemptRef,
    pause_token: String,
    purpose: StopReadPurpose,
    expected: Expected,
    pre: StopPreProof,
}
impl StopReadRequest {
    pub fn matches(&self, key: &AttemptRef, purpose: StopReadPurpose) -> bool {
        &self.reference == key && self.purpose == purpose
    }
    pub fn bound_to_hold(&self, attempt: &Attempt) -> bool {
        self.reference.target == attempt.reference.target
            && self.reference.attempt_id == attempt.reference.attempt_id
            && self.pause_token == attempt.pause_token
    }
    pub fn reader_inputs(&self) -> (&str, &Expected, &StopPreProof) {
        (&self.reference.target.thread_id, &self.expected, &self.pre)
    }
}
impl Attempt {
    pub fn reference(&self) -> &AttemptRef {
        &self.reference
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn dispatch_done(&self) -> bool {
        self.dispatch_done
    }
    pub fn frozen(&self) -> &Frozen {
        &self.frozen
    }
    pub fn reason_code(&self) -> &str {
        &self.reason_code
    }
    pub fn stop_read_request(&self, purpose: StopReadPurpose) -> Result<StopReadRequest> {
        require(
            match purpose {
                StopReadPurpose::ObserveTerminal => matches!(
                    self.phase,
                    Phase::Claimed | Phase::Accepted | Phase::Uncertain
                ),
                StopReadPurpose::Resume => self.phase.terminal() && self.dispatch_done,
            },
            Refusal::NotEligible,
        )?;
        Ok(StopReadRequest {
            reference: self.reference.clone(),
            pause_token: self.pause_token.clone(),
            purpose,
            expected: self.frozen.expected.clone(),
            pre: self.frozen.pre.clone(),
        })
    }
    pub fn route(&self) -> &'static str {
        self.frozen.route.name()
    }
}
/// 只有新插入事务 commit 后才构造。不能 Clone，不能从读取的记录/恢复启动获得。
pub(crate) struct Claim {
    record: Attempt,
}
pub(crate) enum Begin {
    Claimed(Claim),
    Existing(Attempt),
}
#[derive(Clone)]
struct Owner {
    target: Target,
    id: String,
    pause_token: String,
    dispatcher: Dispatcher,
}
impl Owner {
    fn from_record(a: &Attempt) -> Self {
        Self {
            target: a.reference.target.clone(),
            id: a.reference.attempt_id.clone(),
            pause_token: a.pause_token.clone(),
            dispatcher: a.frozen.dispatcher.clone(),
        }
    }
    fn validate(&self, a: &Attempt) -> Result<()> {
        if self.target == a.reference.target
            && self.id == a.reference.attempt_id
            && self.pause_token == a.pause_token
            && self.dispatcher == a.frozen.dispatcher
        {
            Ok(())
        } else {
            Err(Refusal::TargetMismatch)
        }
    }
}
pub(crate) struct WorkerClaim(Owner, std::sync::Arc<WriteBoundary>);
/// 唯一 claim 所有的真实首次写边界；取消与入边界竞争同一个原子量。
/// 由 T4 接在 IPC writer/Invoke 的最后一步，不可包在 HTTP future 或排队指令外。
#[derive(Default)]
pub(crate) struct WriteBoundary(std::sync::atomic::AtomicU8);
pub(crate) struct Entered(std::sync::Arc<WriteBoundary>);
impl WriteBoundary {
    pub fn try_enter(self: &std::sync::Arc<Self>, deadline: std::time::Instant) -> Option<Entered> {
        use std::sync::atomic::Ordering::*;
        if std::time::Instant::now() >= deadline {
            return None;
        }
        self.0.compare_exchange(0, 1, AcqRel, Acquire).ok()?;
        if std::time::Instant::now() >= deadline {
            self.0.store(2, Release);
            None
        } else {
            Some(Entered(self.clone()))
        }
    }
}
impl Drop for Entered {
    fn drop(&mut self) {
        self.0 .0.store(3, std::sync::atomic::Ordering::Release)
    }
}
pub(crate) struct Finished(Owner);
pub(crate) struct NotSent {
    owner: Owner,
    reference: AttemptRef,
}
impl NotSent {
    pub(crate) fn thread_id(&self) -> &str {
        &self.reference.target.thread_id
    }
}
impl Claim {
    pub fn record(&self) -> &Attempt {
        &self.record
    }
    /// 先转为唯一 worker 凭证，即使尚未实际派发、需要直接取消。
    /// 这样 CAS 失败后可刷新同一 attempt 再用不可逆零写状态证明，不丢唯一所有权。
    pub fn into_worker(self) -> WorkerClaim {
        WorkerClaim(Owner::from_record(&self.record), Default::default())
    }
}
impl WorkerClaim {
    /// 只能在真实发送执行体完成、不会再有排队回调后消费。请求超时不是完成；
    /// 丢失 worker 只留未决，由原进程退出证明恢复。
    pub fn completed(&self) -> Result<Finished> {
        require(
            self.1 .0.load(std::sync::atomic::Ordering::Acquire) == 3,
            Refusal::NotEligible,
        )?;
        Ok(Finished(self.0.clone()))
    }
    pub fn boundary(&self) -> std::sync::Arc<WriteBoundary> {
        self.1.clone()
    }
    pub fn cancel_before_write(&self, reference: &AttemptRef) -> Result<NotSent> {
        use std::sync::atomic::Ordering::*;
        require(
            self.0.target == reference.target && self.0.id == reference.attempt_id,
            Refusal::TargetMismatch,
        )?;
        match self.1 .0.compare_exchange(0, 2, AcqRel, Acquire) {
            Ok(_) | Err(2) => {}
            _ => return Err(Refusal::NotEligible),
        }
        Ok(NotSent {
            owner: self.0.clone(),
            reference: reference.clone(),
        })
    }
}
#[derive(Clone, Copy)]
pub(crate) enum DispatchObservation {
    Accepted,
    MayHaveActed,
}

struct Raw {
    host: String,
    thread: String,
    turn: String,
    id: String,
    token: String,
    route: String,
    phase: String,
    revision: i64,
    scope: String,
    pre: String,
    dispatcher: String,
    done: i64,
    terminal: Option<String>,
    reason: String,
}
fn raw(row: &rusqlite::Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        host: row.get(0)?,
        thread: row.get(1)?,
        turn: row.get(2)?,
        id: row.get(3)?,
        token: row.get(4)?,
        route: row.get(5)?,
        phase: row.get(6)?,
        revision: row.get(7)?,
        scope: row.get(8)?,
        pre: row.get(9)?,
        dispatcher: row.get(10)?,
        done: row.get(11)?,
        terminal: row.get(12)?,
        reason: row.get(13)?,
    })
}
fn require(ok: bool, e: Refusal) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(e)
    }
}
fn load(conn: &Connection, target: &Target) -> Result<Option<Attempt>> {
    let sql=format!("SELECT {RECORD_COLS} FROM main.codex_windows_stop_attempt WHERE host_id=? AND thread_id=? AND turn_id=?");
    let Some(raw) = conn
        .query_row(
            &sql,
            params![target.host_id, target.thread_id, target.turn_id],
            raw,
        )
        .optional()?
    else {
        return Ok(None);
    };
    let s: Scope<Target, EvidenceRoute, Expected> = unpack(&raw.scope)?;
    let f = Frozen {
        target: s.target,
        route: s.route,
        expected: s.expected,
        pre: unpack(&raw.pre)?,
        dispatcher: unpack(&raw.dispatcher)?,
    };
    let phase = Phase::from_db(&raw.phase)?;
    let terminal = raw
        .terminal
        .as_deref()
        .map(unpack::<StopProof>)
        .transpose()?;
    let term = terminal
        .as_ref()
        .map(|p| {
            p.validated_terminal(&f.expected, &f.pre)
                .ok_or(Refusal::InvalidEvidence)
        })
        .transpose()?;
    require(
        f.valid()
            && &f.target == target
            && f.target.host_id == raw.host
            && f.target.thread_id == raw.thread
            && f.target.turn_id == raw.turn
            && raw.route == f.route.name()
            && is_lower_uuid(&raw.id)
            && is_lower_uuid(&raw.token)
            && raw.id != raw.token
            && ((phase == Phase::Claimed && raw.revision == 1 && raw.done == 0)
                || (phase != Phase::Claimed && raw.revision >= 2))
            && matches!(raw.done, 0 | 1)
            && raw.reason == phase_reason(phase)
            && match phase {
                Phase::Interrupted => term == Some(StopTerminal::Interrupted),
                Phase::TerminalVerified => term == Some(StopTerminal::OtherTerminal),
                Phase::Resumed => term.is_some() && raw.done == 1,
                _ => term.is_none(),
            },
        Refusal::InvalidEvidence,
    )?;
    let exact:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM main.codex_queue_pause WHERE thread_id=? AND pause_turn_id=? AND pause_token=? AND pause_reason=? AND priority_action_id IS NULL AND linked_pause_token IS NULL)",params![raw.thread,raw.turn,raw.token,HOLD],|r|r.get(0))?;
    require(exact == (phase != Phase::Resumed), Refusal::InvalidEvidence)?;
    Ok(Some(Attempt {
        reference: AttemptRef {
            target: target.clone(),
            attempt_id: raw.id,
            revision: raw.revision,
        },
        phase,
        dispatch_done: raw.done == 1,
        frozen: f,
        reason_code: raw.reason,
        pause_token: raw.token,
        terminal,
    }))
}
fn phase_reason(p: Phase) -> &'static str {
    match p {
        Phase::Claimed => "stop_claimed_unverified",
        Phase::Accepted => "stop_accepted_unverified",
        Phase::Uncertain => "stop_dispatch_uncertain",
        Phase::Interrupted => "stop_interrupt_verified",
        Phase::TerminalVerified => "stop_terminal_only",
        Phase::Resumed => "stop_queue_resumed",
    }
}
fn begin_tx<'a>(conn: &'a Connection, host: &str, write: bool) -> Result<Transaction<'a>> {
    let tx = Transaction::new_unchecked(
        conn,
        if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        },
    )?;
    verify_windows_stop_attempt_schema(&tx)?;
    let known: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.settings WHERE key='remote.host_id' AND value=?)",
        [host],
        |r| r.get(0),
    )?;
    require(is_lower_hex(host, 32) && known, Refusal::TargetMismatch)?;
    Ok(tx)
}
fn current(conn: &Connection, key: &AttemptRef) -> Result<Attempt> {
    require(
        key.target.valid() && key.revision >= 1 && is_lower_uuid(&key.attempt_id),
        Refusal::TargetMismatch,
    )?;
    let a = load(conn, &key.target)?.ok_or(Refusal::Stale)?;
    require(a.reference.attempt_id == key.attempt_id, Refusal::Stale)?;
    // corrupted duplicate/dangling domain holds must never be individually released.
    if a.phase != Phase::Resumed {
        let same = pending(conn, &key.target.host_id, &key.target.thread_id)?
            .is_some_and(|p| p.reference == a.reference);
        require(same, Refusal::InvalidEvidence)?;
    }
    Ok(a)
}
fn exact(conn: &Connection, key: &AttemptRef) -> Result<Attempt> {
    let a = current(conn, key)?;
    require(a.reference.revision == key.revision, Refusal::Stale)?;
    Ok(a)
}
/// 任一孤立/重复的专属暂停或伪造的另一宿主行都拒绝，不覆盖或恢复。
fn pending(conn: &Connection, host: &str, thread: &str) -> Result<Option<Attempt>> {
    require(is_lower_uuid(thread), Refusal::TargetMismatch)?;
    let holds: i64 = conn.query_row(
        "SELECT COUNT(*) FROM main.codex_queue_pause WHERE thread_id=? AND pause_reason=?",
        params![thread, HOLD],
        |r| r.get(0),
    )?;
    let mut stmt=conn.prepare("SELECT host_id,turn_id FROM main.codex_windows_stop_attempt WHERE thread_id=? AND phase!='resumed' LIMIT 2")?;
    let list = stmt
        .query_map([thread], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match list.as_slice() {
        [] if holds == 0 => Ok(None),
        [(h, t)] if holds == 1 && h == host => load(
            conn,
            &Target {
                host_id: h.clone(),
                thread_id: thread.into(),
                session_id: thread.into(),
                turn_id: t.clone(),
            },
        ),
        _ => Err(Refusal::InvalidEvidence),
    }
}
pub(crate) fn read_pending_attempt(
    conn: &Connection,
    host: &str,
    thread: &str,
) -> Result<Option<Attempt>> {
    let tx = begin_tx(conn, host, false)?;
    let a = pending(&tx, host, thread)?;
    tx.commit()?;
    Ok(a)
}
pub(crate) fn read_attempt(conn: &Connection, target: &Target) -> Result<Option<Attempt>> {
    require(target.valid(), Refusal::TargetMismatch)?;
    let tx = begin_tx(conn, &target.host_id, false)?;
    let a = load(&tx, target)?;
    tx.commit()?;
    Ok(a)
}
/// 由调用方在最后的代际/授权门内调用并传回 SQL commit（不是先取 bool 后解锁）。
pub(crate) type Commit<'a> = Box<dyn FnOnce() -> Result<()> + 'a>;
fn commit_guarded(tx: Transaction<'_>, gate: impl FnOnce(Commit<'_>) -> Result<()>) -> Result<()> {
    commit_guarded_observed(tx, gate, None)
}
/// Record the entry into actual SQLite COMMIT, not an intermediate gate
/// wrapper that might still reject expired evidence or device authorization.
fn commit_guarded_observed(
    tx: Transaction<'_>,
    gate: impl FnOnce(Commit<'_>) -> Result<()>,
    commit_entered: Option<&std::cell::Cell<bool>>,
) -> Result<()> {
    let ran = std::cell::Cell::new(false);
    let observed = &ran;
    gate(Box::new(move || {
        if let Some(entered) = commit_entered {
            entered.set(true);
        }
        tx.commit()?;
        observed.set(true);
        Ok(())
    }))?;
    require(ran.get(), Refusal::NotEligible)
}
fn before_proof_deadline(expires_at: std::time::Instant, commit: Commit<'_>) -> Result<()> {
    require(std::time::Instant::now() < expires_at, Refusal::NotEligible)?;
    commit()
}
/// Production claim consumes the actual pre-read handle and its unmodified shared deadline.
/// Tests can exercise the SQL primitive separately; product callers cannot omit the typed proof.
pub(crate) fn begin_with_fresh_pre(
    conn: &Connection,
    f: &Frozen,
    pre: FreshStopPreProof,
    final_admit: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Begin> {
    require(pre.proof() == &f.pre, Refusal::InvalidEvidence)?;
    begin_windows_stop_attempt(conn, f, |commit| {
        final_admit(Box::new(|| before_proof_deadline(pre.expires_at(), commit)))
    })
}
fn begin_windows_stop_attempt(
    conn: &Connection,
    f: &Frozen,
    final_admit: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Begin> {
    require(f.valid(), Refusal::InvalidEvidence)?;
    let t = &f.target;
    let tx = begin_tx(conn, &t.host_id, true)?;
    let active = pending(&tx, &t.host_id, &t.thread_id)?;
    if let Some(a) = load(&tx, t)? {
        tx.commit()?;
        return Ok(Begin::Existing(a));
    }
    require(active.is_none(), Refusal::Held)?;
    // Legacy IPC/async writers take their shared SQLite write right immediately
    // before emitting the first frame. A previously won, still reserved writer
    // must finish before Stop may acquire its hold. The converse check lives
    // in claim_write_right_conn; both compete under SQLite's write transaction.
    let other_writer: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.codex_write_revoke AS w
         JOIN main.codex_actions AS a ON a.action_id=w.action_id
         WHERE a.thread_id=?1 AND a.state='reserved' AND w.claimed_at IS NOT NULL)",
        [&t.thread_id],
        |r| r.get(0),
    )?;
    require(!other_writer, Refusal::Held)?;
    let id = new_uuid();
    let token = new_uuid();
    let now = chrono::Utc::now().timestamp_millis();
    let scope = pack(&Scope {
        target: t,
        route: &f.route,
        expected: &f.expected,
    })?;
    let pre = pack(&f.pre)?;
    let dispatcher = pack(&f.dispatcher)?;
    tx.execute("INSERT INTO main.codex_windows_stop_attempt(host_id,thread_id,turn_id,attempt_id,pause_token,route,phase,revision,scope_json,pre_watermark_json,dispatcher_json,dispatch_done,terminal_json,created_at,updated_at,reason_code) VALUES(?1,?2,?3,?4,?5,?6,'claimed',1,?7,?8,?9,0,NULL,?10,?10,?11)",params![t.host_id,t.thread_id,t.turn_id,id,token,f.route.name(),scope,pre,dispatcher,now,phase_reason(Phase::Claimed)])?;
    tx.execute("INSERT INTO main.codex_queue_pause(thread_id,paused_at,pause_reason,pause_token,pause_turn_id) VALUES(?,?,?,?,?)",params![t.thread_id,now,HOLD,token,t.turn_id])?;
    let a = load(&tx, t)?.ok_or(Refusal::Unavailable)?;
    // 先拿 SQLite 实际写锁，再核对冻结票/授权/截止，绝不等锁后使用过期准入。
    commit_guarded(tx, final_admit)?;
    Ok(Begin::Claimed(Claim { record: a }))
}

/// 改状态前在同一 SQLite 写事务内读回原 scope/watermark 和专属 hold。
/// revision/phase/token 校验落在实际 UPDATE，而非只在 HTTP handler 内判断。
fn persist(
    tx: &Connection,
    a: &Attempt,
    p: Phase,
    done: bool,
    proof: Option<&StopProof>,
) -> Result<()> {
    let proof = proof.map(pack).transpose()?;
    let k = &a.reference;
    require(tx.execute("UPDATE main.codex_windows_stop_attempt SET phase=?1,dispatch_done=?2,terminal_json=?3,reason_code=?4,revision=revision+1,updated_at=?5 WHERE host_id=?6 AND thread_id=?7 AND turn_id=?8 AND attempt_id=?9 AND pause_token=?10 AND revision=?11 AND phase=?12",
        params![p.db(),done,proof,phase_reason(p),chrono::Utc::now().timestamp_millis(),k.target.host_id,k.target.thread_id,k.target.turn_id,k.attempt_id,a.pause_token,k.revision,a.phase.db()])?==1,Refusal::Stale)
}
fn remove_hold(tx: &Connection, a: &Attempt) -> Result<()> {
    let k = &a.reference;
    require(tx.execute("DELETE FROM main.codex_queue_pause WHERE thread_id=? AND pause_token=? AND pause_turn_id=? AND pause_reason=? AND priority_action_id IS NULL AND linked_pause_token IS NULL",params![k.target.thread_id,a.pause_token,k.target.turn_id,HOLD])?==1,Refusal::Stale)
}
fn finish(tx: Transaction<'_>, key: &AttemptRef) -> Result<Attempt> {
    let a = current(&tx, key)?;
    tx.commit()?;
    Ok(a)
}
pub(crate) fn release_known_not_sent(conn: &Connection, n: NotSent) -> Result<()> {
    let k = n.reference;
    let tx = begin_tx(conn, &k.target.host_id, true)?;
    let a = exact(&tx, &k)?;
    n.owner.validate(&a)?;
    require(!a.dispatch_done, Refusal::NotEligible)?;
    // 核对可抢先观察到正式终态，此时 worker 仍可能在首次真正写入之前。
    // 明确赢得零写取消后只收口 dispatch_done；保留已核实的终态、专属暂停和
    // 墓碑资格。必须经显式恢复的最新 revision/证明 CAS，不能在这里解除暂停。
    if a.phase.terminal() {
        persist(&tx, &a, a.phase, true, a.terminal.as_ref())?;
        tx.commit()?;
        return Ok(());
    }
    require(
        matches!(a.phase, Phase::Claimed | Phase::Uncertain),
        Refusal::NotEligible,
    )?;
    remove_hold(&tx, &a)?;
    require(tx.execute("DELETE FROM main.codex_windows_stop_attempt WHERE host_id=? AND thread_id=? AND turn_id=? AND attempt_id=? AND pause_token=? AND revision=? AND phase IN ('claimed','uncertain') AND dispatch_done=0",params![k.target.host_id,k.target.thread_id,k.target.turn_id,k.attempt_id,a.pause_token,k.revision])?==1,Refusal::Stale)?;
    tx.commit()?;
    Ok(())
}
pub(crate) fn record_dispatch(
    conn: &Connection,
    k: &AttemptRef,
    w: &WorkerClaim,
    o: DispatchObservation,
) -> Result<Attempt> {
    let tx = begin_tx(conn, &k.target.host_id, true)?;
    let a = exact(&tx, k)?;
    w.0.validate(&a)?;
    require(
        a.phase == Phase::Claimed
            && !a.dispatch_done
            && (!matches!(o, DispatchObservation::Accepted)
                || matches!(w.1 .0.load(std::sync::atomic::Ordering::Acquire), 1 | 3)),
        Refusal::NotEligible,
    )?;
    persist(
        &tx,
        &a,
        match o {
            DispatchObservation::Accepted => Phase::Accepted,
            DispatchObservation::MayHaveActed => Phase::Uncertain,
        },
        false,
        None,
    )?;
    finish(tx, k)
}
pub(crate) fn mark_dispatch_finished(
    conn: &Connection,
    k: &AttemptRef,
    worker: &Finished,
) -> Result<Attempt> {
    mark_dispatch_finished_guarded(conn, k, worker, |commit| commit())
}
pub(crate) fn mark_dispatch_finished_guarded(
    conn: &Connection,
    k: &AttemptRef,
    worker: &Finished,
    final_admit: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Attempt> {
    let tx = begin_tx(conn, &k.target.host_id, true)?;
    let a = exact(&tx, k)?;
    worker.0.validate(&a)?;
    require(
        a.phase != Phase::Resumed && !a.dispatch_done,
        Refusal::NotEligible,
    )?;
    let p = if a.phase == Phase::Claimed {
        Phase::Uncertain
    } else {
        a.phase
    };
    persist(&tx, &a, p, true, a.terminal.as_ref())?;
    let updated = current(&tx, k)?;
    commit_guarded(tx, final_admit)?;
    Ok(updated)
}
pub(crate) fn record_terminal(
    conn: &Connection,
    k: &AttemptRef,
    fresh: FreshStopProof,
) -> Result<Attempt> {
    record_terminal_guarded(conn, k, fresh, |commit| commit())
}
pub(crate) fn record_terminal_guarded(
    conn: &Connection,
    k: &AttemptRef,
    fresh: FreshStopProof,
    final_admit: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Attempt> {
    require(
        fresh.matches(k, StopReadPurpose::ObserveTerminal),
        Refusal::Stale,
    )?;
    record_terminal_with_sample(
        conn,
        k,
        fresh.proof(),
        |attempt| require(fresh.bound_to_hold(attempt), Refusal::Stale),
        |commit| {
            final_admit(Box::new(|| {
                before_proof_deadline(fresh.expires_at(), commit)
            }))
        },
    )
}
#[cfg(test)]
fn record_terminal_sample(conn: &Connection, k: &AttemptRef, proof: &StopProof) -> Result<Attempt> {
    record_terminal_with_sample(conn, k, proof, |_| Ok(()), |commit| commit())
}
fn record_terminal_with_sample(
    conn: &Connection,
    k: &AttemptRef,
    proof: &StopProof,
    validate_read: impl FnOnce(&Attempt) -> Result<()>,
    final_admit: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Attempt> {
    let tx = begin_tx(conn, &k.target.host_id, true)?;
    let a = exact(&tx, k)?;
    validate_read(&a)?;
    require(
        matches!(a.phase, Phase::Claimed | Phase::Accepted | Phase::Uncertain),
        Refusal::NotEligible,
    )?;
    let terminal = proof.validated_terminal(&a.frozen.expected, &a.frozen.pre);
    let p = match terminal {
        Some(StopTerminal::Interrupted) => Phase::Interrupted,
        Some(StopTerminal::OtherTerminal) => Phase::TerminalVerified,
        _ => return Err(Refusal::InvalidEvidence),
    };
    persist(&tx, &a, p, a.dispatch_done, Some(proof))?;
    let updated = current(&tx, k)?;
    commit_guarded(tx, final_admit)?;
    Ok(updated)
}
/// 必须提交 *新* 隔离读者观测；不能传回库里已保存的 terminal_json 当作现状。
pub(crate) fn resume_verified_attempt(
    conn: &Connection,
    k: &AttemptRef,
    sample: FreshStopProof,
    final_still_current: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Attempt> {
    resume_verified_attempt_observed(
        conn,
        k,
        sample,
        &std::cell::Cell::new(false),
        final_still_current,
    )
}

pub(crate) fn resume_verified_attempt_observed(
    conn: &Connection,
    k: &AttemptRef,
    sample: FreshStopProof,
    commit_entered: &std::cell::Cell<bool>,
    final_still_current: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Attempt> {
    require(sample.matches(k, StopReadPurpose::Resume), Refusal::Stale)?;
    resume_guarded_sample(
        conn,
        k,
        sample.proof(),
        commit_entered,
        |attempt| require(sample.bound_to_hold(attempt), Refusal::Stale),
        |commit| {
            final_still_current(Box::new(|| {
                before_proof_deadline(sample.expires_at(), commit)
            }))
        },
    )
}
#[cfg(test)]
fn resume_with_sample(
    conn: &Connection,
    k: &AttemptRef,
    proof: &StopProof,
    final_still_current: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Attempt> {
    resume_guarded_sample(
        conn,
        k,
        proof,
        &std::cell::Cell::new(false),
        |_| Ok(()),
        final_still_current,
    )
}
fn resume_guarded_sample(
    conn: &Connection,
    k: &AttemptRef,
    proof: &StopProof,
    commit_entered: &std::cell::Cell<bool>,
    validate_read: impl FnOnce(&Attempt) -> Result<()>,
    final_still_current: impl FnOnce(Commit<'_>) -> Result<()>,
) -> Result<Attempt> {
    let tx = begin_tx(conn, &k.target.host_id, true)?;
    let a = current(&tx, k)?;
    validate_read(&a)?;
    if a.phase == Phase::Resumed && k.revision.checked_add(1) == Some(a.reference.revision) {
        commit_entered.set(true);
        tx.commit()?;
        return Ok(a);
    }
    require(k.revision == a.reference.revision, Refusal::Stale)?;
    require(a.phase.terminal() && a.dispatch_done, Refusal::NotEligible)?;
    let old = a.terminal.as_ref().ok_or(Refusal::InvalidEvidence)?;
    require(
        proof.validated_terminal(&a.frozen.expected, &a.frozen.pre) == Some(old.terminal)
            && proof.terminal_end == old.terminal_end
            && proof.sample_len >= old.sample_len,
        Refusal::InvalidEvidence,
    )?;
    remove_hold(&tx, &a)?;
    persist(&tx, &a, Phase::Resumed, true, Some(old))?;
    let resumed = current(&tx, k)?;
    commit_guarded_observed(tx, final_still_current, Some(commit_entered))?;
    Ok(resumed)
}

#[cfg(windows)]
mod lifetime;
#[cfg(test)]
mod tests;
#[cfg(all(test, windows))]
pub(crate) use tests::{prepare_native_fifo_review_fixture, resume_native_fifo_review_fixture};
