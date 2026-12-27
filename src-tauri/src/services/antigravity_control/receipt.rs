//! 只读核销。正式关联只能由已核实的同实例适配器提供，不能从请求或正文推断。
use super::trace::{Outcome as TraceOutcome, Trace};
pub(crate) use crate::database::dao::antigravity_control::ReceiptReason;
use crate::database::dao::antigravity_control::{digest, phase, settle_tx, unknown_tx, ActionKey};
use crate::{monitor::antigravity::transcript, session::ProcessForm};
use rusqlite::{params, Connection, Result, Transaction, TransactionBehavior};
use std::{io::Read, path::Path};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    NotSent,
    /// 已证明尚未创建客户端，但首次 notSent 结算因暂态存储故障失败并已交给监督队列重试。
    /// 上层不得把它当作“可能已启动”写 unknown 或抢占原 Fresh 责任。
    Settling,
    Accepted,
    Applied,
    Unknown,
}
/// 正文没有唯一原生动作 ID，分类结果不包含 applied。
#[derive(Debug, PartialEq, Eq)]
enum MatchResult {
    Checking,
    Observed,
    Unknown,
}
fn classify_match(matches: usize, valid: bool, ambiguous: bool, expired: bool) -> MatchResult {
    match matches {
        _ if !valid || ambiguous || expired => MatchResult::Unknown,
        0 => MatchResult::Checking,
        1 => MatchResult::Observed,
        _ => MatchResult::Unknown,
    }
}

pub(crate) fn classify_receipt(
    attempted: bool,
    accepted: bool,
    same_target: bool,
    linked: usize,
) -> Outcome {
    use Outcome::*;
    match (attempted, accepted, same_target, linked) {
        (false, false, _, 0) => NotSent,
        (true, _, true, 1) => Applied,
        (true, true, true, 0) => Accepted,
        _ => Unknown,
    }
}

pub(crate) struct Target<'a> {
    pub dir: &'a Path,
    pub root: &'a str,
    pub form: ProcessForm,
    pub scope: &'a str,
    pub view: &'a str,
}
/// 独立正式证明绑定的动作、唯一引用摘要与原始步骤。当前真实通道均未提供。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Link {
    pub owner: String,
    pub reference: String,
    pub index: u64,
    pub row_digest: String,
}
pub(crate) fn owner(key: ActionKey<'_>, t: &Target<'_>) -> String {
    digest("receipt", &[key.0, key.1, key.2, t.scope, t.view, t.root])
}

const LIMIT: u64 = 8 * 1024 * 1024;
#[derive(Clone, PartialEq, Eq, serde::Serialize)]
struct Stamp {
    identity: String,
    len: u64,
    modified: std::time::SystemTime,
    change: (i64, i64),
}

#[cfg(unix)]
fn stamp(f: &std::fs::File, _: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata().ok()?;
    if !m.is_file() || m.nlink() != 1 {
        return None;
    }
    let birth = m
        .created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(Stamp {
        identity: format!("{}:{}:{birth}", m.dev(), m.ino()),
        len: m.len(),
        modified: m.modified().ok()?,
        change: (m.ctime(), m.ctime_nsec()),
    })
}

#[cfg(windows)]
fn stamp(f: &std::fs::File, expected: &Path) -> Option<Stamp> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
            GETFINALPATHNAMEBYHANDLE_FLAGS,
        },
    };
    let handle = HANDLE(f.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut buf = vec![0u16; 32768];
    // SAFETY: File 全程持有句柄，缓冲区长度随切片传入。
    let n = unsafe {
        GetFileInformationByHandle(handle, &mut info).ok()?;
        GetFinalPathNameByHandleW(handle, &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(0))
    } as usize;
    if n == 0 || n >= buf.len() || info.nNumberOfLinks != 1 || info.dwFileAttributes & 0x410 != 0 {
        return None;
    }
    let actual = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
    if actual != expected {
        return None;
    }
    let birth = info.ftCreationTime;
    if (info.nFileIndexHigh, info.nFileIndexLow) == (0, 0)
        || (birth.dwHighDateTime, birth.dwLowDateTime) == (0, 0)
    {
        return None;
    }
    Some(Stamp {
        identity: format!(
            "{}:{}:{}:{}:{}",
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
            birth.dwHighDateTime,
            birth.dwLowDateTime
        ),
        len: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        modified: f.metadata().ok()?.modified().ok()?,
        change: (0, 0),
    })
}

fn digest_bytes(domain: &str, fields: &[&[u8]]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for part in ["tuvis.agy.v1", domain]
        .into_iter()
        .map(|s| s.as_bytes().to_vec())
        .chain(fields.iter().map(|f| f.to_vec()))
    {
        h.update((part.len() as u64).to_be_bytes());
        h.update(&part);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum ReadFail {
    Changed,
    Invalid,
}

fn read_bytes(t: &Target<'_>) -> Result<(String, Vec<u8>), ReadFail> {
    use crate::monitor::jsonl::open_nofollow_under;
    use std::io::Read;
    let path = transcript::file(t.dir, t.root)
        .map_err(|_| ReadFail::Invalid)?
        .ok_or(ReadFail::Invalid)?;
    let expected = t
        .dir
        .canonicalize()
        .map_err(|_| ReadFail::Invalid)?
        .join(path.strip_prefix(t.dir).map_err(|_| ReadFail::Invalid)?);
    let f = open_nofollow_under(t.dir, &path).map_err(|_| ReadFail::Invalid)?;
    let before = stamp(&f, &expected).ok_or(ReadFail::Invalid)?;
    if before.len > LIMIT {
        return Err(ReadFail::Invalid);
    }
    let mut bytes = Vec::new();
    (&f).take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadFail::Changed)?;
    let reopened_stamp = open_nofollow_under(t.dir, &path)
        .ok()
        .and_then(|f2| stamp(&f2, &expected));
    let changed = bytes.len() as u64 != before.len
        || stamp(&f, &expected) != Some(before.clone())
        || transcript::file(t.dir, t.root).ok().flatten() != Some(path.clone())
        || reopened_stamp != Some(before.clone());
    if changed {
        return Err(ReadFail::Changed);
    }
    let form = match t.form {
        ProcessForm::App => "app",
        ProcessForm::Cli => "cli",
    };
    Ok((
        digest(
            "file",
            &[
                expected.to_str().ok_or(ReadFail::Invalid)?,
                &before.identity,
                form,
            ],
        ),
        bytes,
    ))
}

/// 跨进程复核只比较受信路径重新打开后的文件元数据，不重读正式记录。
#[cfg(any(target_os = "macos", windows))]
pub(super) fn revision(home: &Path, path: &Path) -> Option<String> {
    let file = crate::monitor::jsonl::open_nofollow_under(home, path).ok()?;
    let data = stamp(&file, &path.canonicalize().ok()?)?;
    Some(digest(
        "client-revision",
        &[&serde_json::to_string(&data).ok()?],
    ))
}

struct PinnedRecord {
    file: std::fs::File,
    stamp: Stamp,
    expected: std::path::PathBuf,
    path: std::path::PathBuf,
    form: ProcessForm,
}

pub(super) fn read(t: &Target<'_>) -> Option<(String, String)> {
    read_pinned(t).map(|(id, text, _)| (id, text))
}

fn read_pinned(t: &Target<'_>) -> Option<(String, String, PinnedRecord)> {
    use crate::monitor::jsonl::open_nofollow_under;
    let path = transcript::file(t.dir, t.root).ok()??;
    let expected = t
        .dir
        .canonicalize()
        .ok()?
        .join(path.strip_prefix(t.dir).ok()?);
    let f = open_nofollow_under(t.dir, &path).ok()?;
    let before = stamp(&f, &expected)?;
    if before.len > LIMIT {
        return None;
    }
    let mut text = String::new();
    (&f).take(LIMIT + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 != before.len
        || stamp(&f, &expected)? != before
        || transcript::file(t.dir, t.root).ok()?? != path
        || stamp(&open_nofollow_under(t.dir, &path).ok()?, &expected)? != before
    {
        return None;
    }
    let form = match t.form {
        ProcessForm::App => "app",
        ProcessForm::Cli => "cli",
    };
    Some((
        digest("file", &[expected.to_str()?, &before.identity, form]),
        text,
        PinnedRecord {
            file: f,
            stamp: before,
            expected,
            path,
            form: t.form,
        },
    ))
}

fn rows(t: &Target<'_>, text: &str, offset: usize, links: &[Link]) -> Option<()> {
    if !text.is_empty() && !text.ends_with('\n') {
        return None;
    }
    let mut previous = None;
    let mut pos = 0;
    let mut matched = false;
    // 原生消息可换号修订。候选必须是该消息唯一一次出现，前后修订均不核销。
    let mut seen = std::collections::HashSet::new();
    let mut candidate = None;
    for (n, line) in text.split_inclusive('\n').enumerate() {
        if n >= 32768 || line.len() > 512 * 1024 {
            return None;
        }
        let row: serde_json::Value = serde_json::from_str(line).ok()?;
        let index = row.get("step_index")?.as_u64()?;
        if !transcript::matches_root(&row, t.root, t.form) || previous.is_some_and(|i| index <= i) {
            return None;
        }
        previous = Some(index);
        if let Some(link) = links.first() {
            let snake = transcript::text(&row, "message_id");
            let camel = transcript::text(&row, "messageId");
            if matches!((snake,camel),(Some(a),Some(b)) if a!=b) {
                return None;
            }
            if let Some(id) = snake.or(camel) {
                if index < link.index {
                    seen.insert(id.to_owned());
                } else if index == link.index {
                    if seen.contains(id) {
                        return None;
                    }
                    candidate = Some(id.to_owned());
                } else if candidate.as_deref() == Some(id) {
                    return None;
                }
            }
        }
        if let Some(link) = links.first().filter(|l| l.index == index) {
            if pos < offset
                || !transcript::completed(&row)
                || transcript::step_type(&row) != "USER_INPUT"
                || digest("row", &[line.trim_end_matches('\n')]) != link.row_digest
            {
                return None;
            }
            matched = true;
        }
        pos += line.len();
    }
    (links.is_empty() || matched).then_some(())
}

/// 只在 SQL 操作期间借连接，文件 I/O 和设备复核在锁外执行。
pub(crate) trait Store {
    fn with_db<R>(&self, f: impl FnOnce(&Connection) -> R) -> R;
    /// 非阻塞尝试借库；DeviceStore 连接互斥被占用时返回 Ok(None)，绝不等待。
    fn try_db<R>(&self, f: impl FnOnce(&Connection) -> R) -> Result<Option<R>, ()> {
        Ok(Some(self.with_db(f)))
    }
    /// 生产/内存设备库可在后台重新取得同一连接；临时单连接测试不提供重试句柄。
    fn retry_store(&self) -> Option<crate::remote::pairing::DeviceStore> {
        None
    }
}
impl Store for Connection {
    fn with_db<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        f(self)
    }
}
impl Store for crate::remote::pairing::DeviceStore {
    fn with_db<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        self.with(f)
    }
    fn try_db<R>(&self, f: impl FnOnce(&Connection) -> R) -> Result<Option<R>, ()> {
        self.try_available(f)
    }
    fn retry_store(&self) -> Option<crate::remote::pairing::DeviceStore> {
        Some(self.clone())
    }
}

/// 先读文件，后以短事务同时冻结水位和派发资格。
pub(crate) fn begin(c: &Connection, key: ActionKey<'_>, t: &Target<'_>) -> Result<bool> {
    begin_if(c, key, t, false, |_| Ok(true))
}
pub(crate) fn begin_if(
    store: &impl Store,
    key: ActionKey<'_>,
    t: &Target<'_>,
    awaiting_submit: bool,
    check: impl FnOnce(&Transaction<'_>) -> Result<bool>,
) -> Result<bool> {
    let Some(watermark) = prepare_watermark(t) else {
        return Ok(false);
    };
    begin_prepared_if(store, key, t, &watermark, awaiting_submit, check)
}

/// 水位预读固定原句柄。正文解析和前缀摘要全部在启动门与数据库事务外完成。
pub(crate) struct Watermark {
    pin: PinnedRecord,
    identity: String,
    prefix: String,
}

pub(crate) fn prepare_watermark(t: &Target<'_>) -> Option<Watermark> {
    let (identity, text, pin) = read_pinned(t)?;
    let rec = transcript::normalize_jsonl(
        text.as_bytes(),
        0,
        transcript::RecordScope {
            root: t.root,
            form: t.form,
        },
        transcript::ScanLimits::default(),
    )
    .ok()?;
    if rec.partial_tail {
        return None;
    }
    let prefix = digest("prefix", &[&text]);
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    crate::r6_harness::watermark_prepared();
    Some(Watermark {
        pin,
        identity,
        prefix,
    })
}

impl Watermark {
    /// 门内仅校验原句柄及同路径重新打开的文件身份、长度和修订；不再读取 JSONL。
    pub(crate) fn current(&self, t: &Target<'_>) -> bool {
        let pin = &self.pin;
        pin.form == t.form
            && transcript::file(t.dir, t.root).ok().flatten().as_ref() == Some(&pin.path)
            && stamp(&pin.file, &pin.expected).as_ref() == Some(&pin.stamp)
            && crate::monitor::jsonl::open_nofollow_under(t.dir, &pin.path)
                .ok()
                .and_then(|f| stamp(&f, &pin.expected))
                .as_ref()
                == Some(&pin.stamp)
    }
}

pub(crate) fn begin_prepared_if(
    store: &impl Store,
    key: ActionKey<'_>,
    t: &Target<'_>,
    watermark: &Watermark,
    awaiting_submit: bool,
    check: impl FnOnce(&Transaction<'_>) -> Result<bool>,
) -> Result<bool> {
    if !watermark.current(t) {
        return Ok(false);
    }
    store.with_db(|c| {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        if !check(&tx)? {
            return Ok(false);
        }
        let inserted = tx.execute(
            "INSERT INTO agy_watermarks(device,host,action,identity,bytes,prefix)
         SELECT device,host,action,?6,?7,?8 FROM agy_actions
         WHERE device=?1 AND host=?2 AND action=?3 AND scope=?4 AND view=?5
           AND phase='reserved' AND kind='send'",
            params![
                key.0,
                key.1,
                key.2,
                t.scope,
                t.view,
                watermark.identity,
                watermark.pin.stamp.len as i64,
                watermark.prefix
            ],
        )?;
        if inserted != 1 || !settle_tx(&tx, key, "reserved", "dispatching", None)? {
            return Ok(false);
        }
        // 同一事务让其他连接知道首次提交仍在进行；老通道不设置此标记。
        if awaiting_submit
            && tx.execute(
                "UPDATE agy_actions SET reason='awaitingSubmit'
            WHERE device=?1 AND host=?2 AND action=?3 AND phase='dispatching' AND reason IS NULL",
                key,
            )? != 1
        {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    })
}

pub(crate) fn readable_phase(c: &Connection, key: ActionKey<'_>) -> Result<String> {
    c.query_row("SELECT CASE WHEN phase='dispatching' AND reason='awaitingSubmit' THEN 'checking' ELSE phase END
        FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3", key,|r|r.get(0))
}

/// expired 由经取证的通道预算决定。复核闭包只读，文件 I/O 不跨数据库事务。
pub(crate) fn reconcile(
    store: &impl Store,
    key: ActionKey<'_>,
    t: &Target<'_>,
    accepted: bool,
    expired: bool,
    links: &[Link],
    mut current: impl FnMut() -> bool,
) -> Result<String> {
    let from = store.with_db(|c| readable_phase(c, key))?;
    if !matches!(from.as_str(), "dispatching" | "accepted" | "unknown") {
        return Ok(from);
    }
    let (id, len, prefix, scope, view): (String, u32, String, String, String) =
        store.with_db(|c| {
            c.query_row(
                "SELECT identity,bytes,prefix,scope,view
         FROM agy_watermarks JOIN agy_actions USING(device,host,action)
         WHERE device=?1 AND host=?2 AND action=?3",
                key,
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
        })?;
    let len = len as usize;
    let target_before = scope == t.scope && view == t.view && current();
    let record_valid = target_before
        && links.len() <= 256
        && read(t).is_some_and(|(actual, text)| {
            actual == id
                && text
                    .get(..len)
                    .is_some_and(|p| digest("prefix", &[p]) == prefix)
                && rows(t, &text, len, links).is_some()
        });
    let target_valid = target_before && current();
    let count = match links.first() {
        None => 0,
        Some(l)
            if l.owner == owner(key, t) && links.len() <= 256 && links.iter().all(|v| v == l) =>
        {
            1
        }
        _ => 2,
    };
    // 回读期间其他连接可能已受理或结算，只对事务内的最新阶段作决定。
    store.with_db(|c| {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let from = readable_phase(&tx, key)?;
        if !matches!(from.as_str(), "dispatching" | "accepted" | "unknown") {
            tx.commit()?;
            return Ok(from);
        }
        match classify_receipt(
            true,
            !expired && (accepted || from == "accepted"),
            target_valid && record_valid,
            count,
        ) {
            Outcome::Applied => {
                if !settle_tx(&tx, key, &from, "applied", Some(&links[0].reference))? {
                    unknown_tx(&tx, key, &from, ReceiptReason::ReferenceConflict)?;
                }
            }
            Outcome::Accepted => {
                settle_tx(&tx, key, &from, "accepted", None)?;
            }
            _ => {
                let reason = if !target_valid {
                    ReceiptReason::TargetInvalid
                } else if count > 1 {
                    ReceiptReason::ReferenceConflict
                } else if !record_valid {
                    ReceiptReason::RecordInvalid
                } else if expired {
                    ReceiptReason::ReceiptTimeout
                } else {
                    ReceiptReason::Unconfirmed
                };
                unknown_tx(&tx, key, &from, reason)?;
            }
        }
        let result = phase(&tx, key)?;
        tx.commit()?;
        Ok(result)
    })
}
/// 开发实测回读：只核对原动作、目标与正式记录，不产生任何重发。
/// 本次证据是否确认「已观察到原会话更新」；与账本当前阶段分开，避免旧 observed 触发放闸。
#[derive(Debug, Clone)]
pub(crate) struct ObservedOutcome {
    pub phase: String,
    pub confirmed: bool,
}

/// query 与后台 worker 共用原动作单飞核对（WP3 Task 10）：同动作同时至多一次完整回读，
/// 并发 GET 复用已登记进行态（checking）不重发完整检查。
static RECONCILE_SINGLEFLIGHT: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<(String, String, String)>>,
> = std::sync::OnceLock::new();

pub(crate) struct ReconcileFlightGuard {
    key: (String, String, String),
}

impl Drop for ReconcileFlightGuard {
    fn drop(&mut self) {
        if let Some(set) = RECONCILE_SINGLEFLIGHT.get() {
            set.lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.key);
        }
    }
}

pub(crate) fn reconcile_singleflight_claim(
    key: &(String, String, String),
) -> Option<ReconcileFlightGuard> {
    let set = RECONCILE_SINGLEFLIGHT
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    let mut guard = match set.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if guard.insert(key.clone()) {
        Some(ReconcileFlightGuard { key: key.clone() })
    } else {
        None
    }
}

/// 独立复核原窗有效后才区分同根竞争。其他窗口缺帧只能否决新写。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ownership {
    Valid,
    Competing,
    Invalid,
}
impl From<bool> for Ownership {
    fn from(valid: bool) -> Self {
        if valid {
            Self::Valid
        } else {
            Self::Invalid
        }
    }
}

pub(crate) fn reconcile_observed<O: Into<Ownership>>(
    store: &impl Store,
    key: ActionKey<'_>,
    t: &Target<'_>,
    body_digest: &str,
    expired: bool,
    current: impl FnMut() -> O,
) -> Result<String, rusqlite::Error> {
    Ok(reconcile_observed_evidence(store, key, t, body_digest, expired, current)?.phase)
}

pub(crate) fn reconcile_observed_evidence<O: Into<Ownership>>(
    store: &impl Store,
    key: ActionKey<'_>,
    t: &Target<'_>,
    body_digest: &str,
    expired: bool,
    current: impl FnMut() -> O,
) -> Result<ObservedOutcome, rusqlite::Error> {
    let flight_key = (key.0.to_owned(), key.1.to_owned(), key.2.to_owned());
    let Some(guard) = reconcile_singleflight_claim(&flight_key) else {
        return Ok(ObservedOutcome {
            phase: store.with_db(|c| readable_phase(c, key))?,
            confirmed: false,
        });
    };
    reconcile_in_flight(&guard, store, t, body_digest, expired, current)
}

pub(crate) fn reconcile_in_flight<O: Into<Ownership>>(
    guard: &ReconcileFlightGuard,
    store: &impl Store,
    t: &Target<'_>,
    body_digest: &str,
    expired: bool,
    mut current: impl FnMut() -> O,
) -> Result<ObservedOutcome, rusqlite::Error> {
    let key = (
        guard.key.0.as_str(),
        guard.key.1.as_str(),
        guard.key.2.as_str(),
    );
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    crate::r6_harness::flow::receipt_barrier();
    // 以真实阶段判断是否可核对：awaitingSubmit 只是对外 reading 映射，不能被误判为
    // 不可核对的 checking 而跳过观察结算。
    let from = store.with_db(|c| phase(c, key))?;
    if !matches!(
        from.as_str(),
        "dispatching" | "accepted" | "unknown" | "observed"
    ) {
        let phase = store.with_db(|c| readable_phase(c, key))?;
        return Ok(ObservedOutcome {
            phase,
            confirmed: false,
        });
    }
    let (id, len, prefix, scope, view): (String, u32, String, String, String) =
        store.with_db(|c| {
            c.query_row(
                "SELECT identity,bytes,prefix,scope,view
                 FROM agy_watermarks JOIN agy_actions USING(device,host,action)
                 WHERE device=?1 AND host=?2 AND action=?3",
                key,
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
        })?;
    let len = len as usize;
    let before = if scope == t.scope && view == t.view {
        current().into()
    } else {
        Ownership::Invalid
    };
    let target_before = before != Ownership::Invalid;
    #[derive(Clone, Copy, PartialEq)]
    enum Evidence {
        Verified { matches: usize, partial_tail: bool },
        Retryable,
        Invalid(ReceiptReason),
    }
    let trace = Trace::current();
    let scan = trace.begin("D1.01");
    let evidence = {
        let snapshot = if target_before {
            match read_bytes(t) {
                Ok(v) => Some(Ok(v)),
                Err(ReadFail::Changed) => Some(Err(())),
                Err(ReadFail::Invalid) => None,
            }
        } else {
            None
        };
        match snapshot {
            Some(Ok((actual, bytes)))
                if actual == id
                    && bytes
                        .get(..len)
                        .is_some_and(|p| digest_bytes("prefix", &[p]) == prefix) =>
            {
                match crate::monitor::antigravity::transcript::normalize_jsonl(
                    &bytes,
                    0,
                    crate::monitor::antigravity::transcript::RecordScope {
                        root: t.root,
                        form: t.form,
                    },
                    crate::monitor::antigravity::transcript::ScanLimits::default(),
                ) {
                    Ok(rec) => {
                        match crate::monitor::antigravity::transcript::new_completed_inputs(
                            &rec, len as u64,
                        ) {
                            Ok(inputs) => {
                                let m = inputs
                                    .iter()
                                    .filter(|i| {
                                        i.content.as_deref().is_some_and(|body| {
                                            digest("dev-body", &[body]) == *body_digest
                                        })
                                    })
                                    .count();
                                Evidence::Verified {
                                    matches: m,
                                    partial_tail: rec.partial_tail,
                                }
                            }
                            Err(_) => Evidence::Invalid(ReceiptReason::RecordInvalid),
                        }
                    }
                    Err(crate::monitor::antigravity::transcript::RecordError::BudgetExceeded) => {
                        Evidence::Invalid(ReceiptReason::RecordInvalid)
                    }
                    Err(_) => Evidence::Invalid(ReceiptReason::RecordInvalid),
                }
            }
            Some(Err(())) => Evidence::Retryable,
            _ => Evidence::Invalid(ReceiptReason::ReferenceConflict),
        }
    };
    match evidence {
        Evidence::Verified {
            partial_tail: false,
            ..
        } => scan.ok(),
        Evidence::Verified {
            partial_tail: true, ..
        }
        | Evidence::Retryable => scan.end(TraceOutcome::Unknown, "partial_tail"),
        Evidence::Invalid(_) => scan.end(TraceOutcome::Blocked, "record_untrusted"),
    }
    let classify = trace.begin("D1.02");
    let after = if target_before {
        current().into()
    } else {
        Ownership::Invalid
    };
    let target_valid = target_before && after != Ownership::Invalid;
    let competing = before == Ownership::Competing || after == Ownership::Competing;
    // 归一化已排除尾部半行。它不能抹去完整行已证明的冲突，也不能参与正向认领。
    let conflict = matches!(
        evidence,
        Evidence::Verified { matches, .. } if matches > 1 || (matches > 0 && competing)
    );
    let outcome = match evidence {
        Evidence::Verified {
            partial_tail: true, ..
        }
        | Evidence::Retryable
            if target_valid && !conflict =>
        {
            MatchResult::Checking
        }
        Evidence::Verified { matches, .. } => {
            classify_match(matches, target_valid, conflict, expired)
        }
        Evidence::Invalid(_) => classify_match(0, target_valid, true, expired),
        Evidence::Retryable => MatchResult::Unknown,
    };
    let confirmed = outcome == MatchResult::Observed;
    match outcome {
        MatchResult::Observed => classify.ok(),
        MatchResult::Checking => classify.end(TraceOutcome::Unknown, "no_match"),
        MatchResult::Unknown if !target_valid => {
            classify.end(TraceOutcome::Blocked, "target_changed")
        }
        MatchResult::Unknown => classify.end(TraceOutcome::Unknown, "ambiguous"),
    }
    store.with_db(|c| {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        // 事务内按真实阶段结算（awaitingSubmit 只是对外 reading 映射，不能作为更新条件）。
        let actual = phase(&tx, key)?;
        if !matches!(
            actual.as_str(),
            "dispatching" | "accepted" | "unknown" | "observed"
        ) {
            let result = readable_phase(&tx, key)?;
            tx.commit()?;
            return Ok(ObservedOutcome {
                phase: result,
                confirmed: false,
            });
        }
        // 人工结算和确证的冲突都不可被迟到读改写。普通超时允许以后只读补证。
        let frozen: bool = tx.query_row(
            "SELECT coalesce(reason IN ('manualNotObserved','manualConfirm','evidence_conflict'),0)
             FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",
            key,
            |r| r.get(0),
        )?;
        if frozen || conflict {
            if !frozen && conflict {
                use crate::database::dao::antigravity_control as ledger;
                if actual == "unknown" {
                    ledger::checked(tx.execute(
                        "UPDATE agy_actions SET reason='evidence_conflict'
                        WHERE device=?1 AND host=?2 AND action=?3 AND phase='unknown'",
                        key,
                    )?)?;
                    ledger::audit_with_reason(
                        &tx,
                        key,
                        "unknown",
                        chrono::Utc::now().timestamp_millis(),
                        Some("evidence_conflict"),
                    )?;
                } else if !ledger::settle_with_reason(
                    &tx,
                    key,
                    &actual,
                    "unknown",
                    None,
                    Some("evidence_conflict"),
                )? {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
            }
            let phase = readable_phase(&tx, key)?;
            tx.commit()?;
            return Ok(ObservedOutcome {
                phase,
                confirmed: false,
            });
        }
        match outcome {
            // 只读核对确认原会话出现正式输入：dispatching/accepted 结算为 observed；
            // 已 unknown 的动作（如重启恢复后尚未核对）也可凭本次有效证据回到 observed，
            // 由用户人工确认，不自动重发、不冒充 applied。
            MatchResult::Observed
                if matches!(actual.as_str(), "dispatching" | "accepted" | "unknown") =>
            {
                let _ = settle_tx(&tx, key, &actual, "observed", None)?;
            }
            MatchResult::Checking => {
                // 尚无正式记录证据：保持 checking（dispatching）/ unknown / observed，不写 accepted。
            }
            MatchResult::Observed => {}
            MatchResult::Unknown => {
                let carried = match &evidence {
                    Evidence::Invalid(r) => Some(*r),
                    _ => None,
                };
                let reason = if !target_valid {
                    ReceiptReason::TargetInvalid
                } else if let Some(r) = carried {
                    r
                } else if expired {
                    ReceiptReason::ReceiptTimeout
                } else {
                    ReceiptReason::ReferenceConflict
                };
                // 已取得 observed 业务证据时，短暂目标/读取失败不得降级抹去证据；
                // 仅未观察到的 dispatching/accepted 在超时或无效时进入 unknown。
                if matches!(actual.as_str(), "dispatching" | "accepted") {
                    let _ = unknown_tx(&tx, key, &actual, reason)?;
                }
            }
        }
        let result = readable_phase(&tx, key)?;
        tx.commit()?;
        Ok(ObservedOutcome {
            phase: result,
            confirmed,
        })
    })
}

/// 本次证据确认 observed 后，在事务内复核原动作阶段仍为 observed/applied 并按所有者释放闸。
/// 并发查询已把动作降级为 unknown 时返回 false，不释放等待闸。
pub(crate) fn finalize_observed_release(
    store: &impl Store,
    key: ActionKey<'_>,
    device: &str,
    host: &str,
    action: &str,
) -> Result<bool, rusqlite::Error> {
    store.with_db(|c| {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let actual = phase(&tx, key)?;
        if !matches!(actual.as_str(), "observed" | "applied") {
            tx.commit()?;
            return Ok(false);
        }
        crate::remote::antigravity_control::outbox::release_waiting(&tx, device, host, action)?;
        tx.commit()?;
        Ok(true)
    })
}

/// 最终结算：按数据库真实阶段（不把 awaitingSubmit 折叠为 checking）将未观察到
/// 正式输入的未确认动作统一降为 unknown；已 observed 的业务证据保留不降级。
pub(crate) fn finalize_unknown(
    store: &impl Store,
    key: ActionKey<'_>,
    reason: ReceiptReason,
) -> Result<String, rusqlite::Error> {
    store.with_db(|c| {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let from = phase(&tx, key)?;
        // 已 observed 的业务证据不因最终结算失败或客户端未退出而抹去。
        if matches!(from.as_str(), "dispatching" | "accepted" | "unknown") && from != "unknown" {
            let _ = unknown_tx(&tx, key, &from, reason)?;
        }
        let result = phase(&tx, key)?;
        tx.commit()?;
        Ok(result)
    })
}

/// 最终降级与按所有者释放 lane 等待闸在同一事务完成；失败时保留原状态与阻断。
/// observed 已有业务证据时保留 observed（仅释放本动作等待闸），不抹去已观察事实。
pub(crate) fn finalize_unknown_release(
    store: &impl Store,
    key: ActionKey<'_>,
    reason: ReceiptReason,
    device: &str,
    host: &str,
    action: &str,
) -> Result<String, rusqlite::Error> {
    store.with_db(|c| {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let from = phase(&tx, key)?;
        // 只有已进入可结算阶段才允许降级并释放 lane；reserved/notSent 等未提交阶段
        // 不得因启动后错误而放闸（由原 Fresh/恢复路径处理）。
        if !matches!(
            from.as_str(),
            "dispatching" | "accepted" | "unknown" | "observed"
        ) {
            let result = from.clone();
            tx.commit()?;
            return Ok(result);
        }
        // observed 已有业务证据：保留 observed，仅释放本动作等待闸，不降级抹去证据。
        if matches!(from.as_str(), "dispatching" | "accepted") {
            if !unknown_tx(&tx, key, &from, reason)? {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
        }
        crate::remote::antigravity_control::outbox::release_waiting(&tx, device, host, action)?;
        let result = phase(&tx, key)?;
        tx.commit()?;
        Ok(result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{dao::antigravity_control::*, schema};
    use rusqlite::Connection;

    #[test]
    fn agy_p4_t12_receipt() {
        use Outcome::*;
        assert_eq!(classify_receipt(false, false, true, 0), NotSent);
        assert_eq!(classify_receipt(true, true, true, 0), Accepted);
        assert_eq!(classify_receipt(true, false, true, 1), Applied);
        assert_eq!(classify_receipt(true, true, false, 1), Unknown);
        assert_eq!(classify_receipt(true, true, true, 2), Unknown);
    }

    #[test]
    fn agy_p4_t12_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("actions");
        let c = Connection::open(&db).unwrap();
        schema::init(&c).unwrap();
        let a = NewAction {
            device: device_key("dev"),
            device_name: "test".into(),
            host: "h".into(),
            action: "a".into(),
            session: "card".into(),
            scope: digest("scope", &[]),
            view: digest("view", &[]),
            kind: "send".into(),
            fingerprint: digest("request", &[]),
            phase: "reserved".into(),
            created_ms: 1,
        };
        let key = (a.device.as_str(), "h", "a");
        reserve(&c, &a).unwrap();
        let t = Target {
            dir: dir.path(),
            root: "root",
            form: ProcessForm::Cli,
            scope: &a.scope,
            view: &a.view,
        };
        let file = dir.path().join("brain/root").join(transcript::LOG);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let row = |i: u64, k: &str| {
            format!("{{\"step_index\":{i},\"type\":\"{k}\",\"status\":\"DONE\",\"content\":\"same\"}}\n")
        };
        let old = row(0, "USER_INPUT");
        std::fs::write(&file, &old).unwrap();
        let alias = file.with_extension("alias");
        std::fs::hard_link(&file, &alias).unwrap();
        assert!(!begin(&c, key, &t).unwrap());
        std::fs::remove_file(&alias).unwrap();
        assert!(begin(&c, key, &t).unwrap());
        let after = format!(
            "{old}{}{}{}",
            row(1, "USER_INPUT"),
            row(2, "SYSTEM_MESSAGE"),
            row(3, "USER_INPUT")
        );
        std::fs::write(&file, &after).unwrap();
        let check = |c: &Connection, expired, links: &[Link]| {
            reconcile(c, key, &t, true, expired, links, || true).unwrap()
        };
        assert_eq!(check(&c, false, &[]), "accepted");
        assert_eq!(check(&c, true, &[]), "unknown");
        assert_eq!(check(&c, false, &[]), "unknown");
        drop(c);
        let c = Connection::open(&db).unwrap();
        let link = |i: u64| Link {
            owner: owner(key, &t),
            reference: digest("native", &[&i.to_string()]),
            index: i,
            row_digest: digest("row", &[row(i, "USER_INPUT").trim_end()]),
        };
        assert!(!begin(&c, key, &t).unwrap());
        let mut other = link(1);
        other.owner = owner((&a.device, "h", "other"), &t);
        assert_eq!(check(&c, false, &[other]), "unknown");
        let mut calls = 0;
        assert_eq!(
            reconcile(&c, key, &t, true, false, &[link(1)], || {
                calls += 1;
                calls == 1
            })
            .unwrap(),
            "unknown"
        );
        assert_eq!(calls, 2);
        let saved = file.with_extension("saved");
        std::fs::rename(&file, &saved).unwrap();
        std::fs::write(&file, &after).unwrap();
        assert_eq!(check(&c, false, &[link(1)]), "unknown");
        std::fs::rename(&saved, &file).unwrap();
        std::fs::write(&file, format!("{after}{}", row(1, "USER_INPUT"))).unwrap();
        assert_eq!(check(&c, false, &[link(1)]), "unknown");
        std::fs::write(&file, &after).unwrap();
        assert_eq!(check(&c, false, &[link(0)]), "unknown");
        assert_eq!(check(&c, false, &[link(1), link(3)]), "unknown");
        std::fs::write(&file, after.replacen("same", "diff", 1)).unwrap();
        assert_eq!(check(&c, false, &[link(1)]), "unknown");
        std::fs::write(&file, "").unwrap();
        assert_eq!(check(&c, false, &[link(1)]), "unknown");
        std::fs::write(&file, &after).unwrap();
        c.execute_batch(
            "CREATE TRIGGER block BEFORE INSERT ON write_audit BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
        assert!(reconcile(&c, key, &t, true, false, &[link(1)], || true).is_err());
        assert_eq!(phase(&c, key).unwrap(), "unknown");
        c.execute_batch("DROP TRIGGER block").unwrap();
        assert_eq!(check(&c, false, &[link(1), link(1)]), "applied");
        assert!(!settle(&c, key, "dispatching", "accepted", None).unwrap());
        assert_eq!(
            reserve(&c, &a).unwrap(),
            Reservation::Replay("applied".into())
        );
    }
    #[test]
    fn agy_p4_t12_same_ref_race() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let c = Connection::open(&path).unwrap();
        schema::init(&c).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut workers = vec![];
        for action in ["one", "two"] {
            let a = NewAction {
                device: device_key(action),
                device_name: "test".into(),
                host: "h".into(),
                action: action.into(),
                session: "card".into(),
                scope: digest("scope", &[]),
                view: digest("view", &[]),
                kind: "answer".into(),
                fingerprint: digest("request", &[]),
                phase: "reserved".into(),
                created_ms: 1,
            };
            reserve(&c, &a).unwrap();
            assert!(settle(
                &c,
                (&a.device, "h", action),
                "reserved",
                "dispatching",
                None
            )
            .unwrap());
            let conn = Connection::open(&path).unwrap();
            let ready = barrier.clone();
            workers.push(std::thread::spawn(move || {
                ready.wait();
                settle(
                    &conn,
                    (&a.device, "h", action),
                    "dispatching",
                    "applied",
                    Some(&digest("native", &["one"])),
                )
                .unwrap()
            }));
        }
        assert_eq!(
            workers
                .into_iter()
                .map(|w| w.join().unwrap() as usize)
                .sum::<usize>(),
            1
        );
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM write_audit WHERE result='applied'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    fn exercise(case: &str) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("actions");
        let c = Connection::open(&db).unwrap();
        schema::init(&c).unwrap();
        let a = NewAction {
            device: device_key("dev"),
            device_name: "test".into(),
            host: "h".into(),
            action: "a".into(),
            session: "card".into(),
            scope: digest("scope", &[]),
            view: digest("view", &[]),
            kind: "send".into(),
            fingerprint: digest("request", &[]),
            phase: "reserved".into(),
            created_ms: 1,
        };
        let key = (a.device.as_str(), "h", "a");
        reserve(&c, &a).unwrap();
        let t = Target {
            dir: dir.path(),
            root: "root",
            form: ProcessForm::Cli,
            scope: &a.scope,
            view: &a.view,
        };
        let file = dir.path().join("brain/root").join(transcript::LOG);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();

        let row = |i, name: &str, id: &str| {
            format!("{{\"step_index\":{i},\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"{name}\":\"{id}\",\"content\":\"v{i}\"}}\n")
        };
        let old = row(0, "message_id", "prior");
        std::fs::write(&file, &old).unwrap();
        assert!(begin(&c, key, &t).unwrap());
        let next = row(
            1,
            "messageId",
            if case == "prior" { "prior" } else { "new" },
        );
        let tail = if case == "later" {
            row(2, "message_id", "new")
        } else {
            String::new()
        };
        std::fs::write(&file, format!("{old}{next}{tail}")).unwrap();
        let link = Link {
            owner: owner(key, &t),
            reference: digest("native", &["n"]),
            index: 1,
            row_digest: digest("row", &[next.trim_end()]),
        };
        let other = Connection::open(&db).unwrap();
        if case == "restart" {
            recover_interrupted(&other, 2).unwrap();
        }
        let mut calls = 0;
        let links = if case == "timeout" {
            vec![]
        } else {
            vec![link]
        };
        let result = reconcile(&c, key, &t, false, case == "timeout", &links, || {
            calls += 1;
            if calls == 2 && matches!(case, "timeout" | "success" | "conflict" | "terminal") {
                let to = if case == "terminal" {
                    "notSent"
                } else {
                    "accepted"
                };
                let prior = digest("native", &["other"]);
                assert!(settle(
                    &other,
                    key,
                    "dispatching",
                    to,
                    (case == "conflict").then_some(prior.as_str())
                )
                .unwrap());
            }
            case != "invalid"
        })
        .unwrap();
        let (expected, reason, audits) = match case {
            "success" | "restart" => ("applied", None, 4),
            "terminal" => ("notSent", None, 3),
            "timeout" => ("unknown", Some("receiptTimeout"), 4),
            "invalid" => ("unknown", Some("targetInvalid"), 3),
            "conflict" => ("unknown", Some("referenceConflict"), 4),
            _ => ("unknown", Some("recordInvalid"), 3),
        };
        assert_eq!(result, expected);
        assert_eq!(
            c.query_row("SELECT reason FROM agy_actions", [], |r| r
                .get::<_, Option<String>>(0))
                .unwrap()
                .as_deref(),
            reason
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM write_audit", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            audits
        );
        if let Some(code) = reason.or((case == "restart").then_some("restartDispatching")) {
            assert_eq!(
                c.query_row(
                    "SELECT count(*) FROM write_audit WHERE summary LIKE '%' || ?1",
                    [code],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
        }
    }
    #[test]
    fn agy_p4_t12_prior() {
        exercise("prior");
    }
    #[test]
    fn agy_p4_t12_later() {
        exercise("later");
    }
    #[test]
    fn agy_p4_t12_timeout() {
        exercise("timeout");
    }
    #[test]
    fn agy_p4_t12_success() {
        exercise("success");
    }
    #[test]
    fn agy_p4_t12_restart() {
        exercise("restart");
    }
    #[test]
    fn agy_p4_t12_invalid() {
        exercise("invalid");
    }
    #[test]
    fn agy_p4_t12_conflict() {
        exercise("conflict");
    }
    #[test]
    fn agy_p4_t12_terminal() {
        exercise("terminal");
    }
}

#[cfg(test)]
mod r2_observed_tests {
    use super::*;
    use crate::database::{dao::antigravity_control::*, schema};

    #[test]
    fn agy_r6_t09_01_envelope_receipt() {
        let wrapped = concat!(
            "<USER_REQUEST>\nhi\n</USER_REQUEST>\n",
            "<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-26T13:30:27+08:00.\n</ADDITIONAL_METADATA>\n",
            "<USER_SETTINGS_CHANGE>\nThe user changed setting …\n</USER_SETTINGS_CHANGE>"
        );
        let row = |index, id: &str, content: &str| {
            let value = serde_json::json!({
                "step_index":index,"message_id":id,"type":"USER_INPUT","status":"DONE",
                "source":"USER_EXPLICIT","content":content,"created_at":"2026-12-26T05:30:27Z"
            });
            format!("{value}\r\n")
        };
        let old = row(0, "old", "hi");
        let revised = row(1, "old", wrapped);
        let new = row(2, "new", wrapped);
        let duplicate = row(3, "other", "hi");
        let malformed = row(4, "bad", &format!("{wrapped}\n<USER_SETTINGS_CHANGE>extra"));
        for (suffix, expected) in [
            (revised.clone(), "checking"),
            (format!("{revised}{new}"), "observed"),
            (format!("{new}{duplicate}"), "unknown"),
            (format!("{duplicate}{malformed}"), "unknown"),
            (duplicate.replace("USER_EXPLICIT", "SYSTEM"), "unknown"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let c = Connection::open_in_memory().unwrap();
            schema::init(&c).unwrap();
            let a = NewAction {
                device: device_key("dev"),
                device_name: "test".into(),
                host: "h".into(),
                action: "a".into(),
                session: "card".into(),
                scope: digest("scope", &[]),
                view: digest("view", &[]),
                kind: "send".into(),
                fingerprint: digest("request", &[]),
                phase: "reserved".into(),
                created_ms: 1,
            };
            let key = (a.device.as_str(), "h", "a");
            reserve(&c, &a).unwrap();
            let target = Target {
                dir: dir.path(),
                root: "root",
                form: ProcessForm::Cli,
                scope: &a.scope,
                view: &a.view,
            };
            let file = dir.path().join("brain/root").join(transcript::LOG);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, &old).unwrap();
            assert!(begin_if(&c, key, &target, true, |_| Ok(true)).unwrap());
            let raw = format!("{old}{suffix}");
            std::fs::write(&file, &raw).unwrap();
            let body = digest("dev-body", &["hi"]);
            let result =
                reconcile_observed_evidence(&c, key, &target, &body, false, || true).unwrap();
            assert_eq!(result.phase, expected);
            assert_eq!(result.confirmed, expected == "observed");
            assert_eq!(std::fs::read(&file).unwrap(), raw.as_bytes());
            let stored: i64 = c
                .query_row("SELECT bytes FROM agy_watermarks", [], |r| r.get(0))
                .unwrap();
            assert_eq!(stored, old.len() as i64);
        }
    }

    #[test]
    fn agy_r2_t18_observed_classification_never_fakes_accepted() {
        // 0 匹配且未超时 → checking（不写 accepted）；超时 → unknown；1 匹配 → observed；>1 → unknown。
        use MatchResult::*;
        assert_eq!(classify_match(0, true, false, false), Checking);
        assert_eq!(classify_match(0, true, false, true), Unknown);
        assert_eq!(classify_match(1, true, false, false), Observed);
        assert_eq!(classify_match(1, true, false, true), Unknown);
        assert_eq!(classify_match(2, true, false, false), Unknown);
        assert_eq!(classify_match(1, false, false, false), Unknown);
        assert_eq!(classify_match(1, true, true, false), Unknown);
    }

    #[test]
    fn agy_r2_t18_finalize_unknown_covers_observed_and_awaiting_submit() {
        // observed 的业务证据保留不降级；awaitingSubmit 的 dispatching 按真实阶段降级 unknown。
        let c = Connection::open_in_memory().unwrap();
        schema::init(&c).unwrap();
        for (target_phase, reason) in [("observed", None), ("dispatching", Some("awaitingSubmit"))]
        {
            let a = NewAction {
                device: device_key("dev"),
                device_name: "test".into(),
                host: "h".into(),
                action: "a".into(),
                session: "card".into(),
                scope: digest("scope", &[]),
                view: digest("view", &[]),
                kind: "send".into(),
                fingerprint: digest("request", &[]),
                phase: "reserved".into(),
                created_ms: 1,
            };
            let key = (a.device.as_str(), "h", "a");
            c.execute("DELETE FROM agy_actions", []).unwrap();
            reserve(&c, &a).unwrap();
            assert!(settle(&c, key, "reserved", "dispatching", None).unwrap());
            if let Some(reason) = reason {
                c.execute(
                    "UPDATE agy_actions SET reason=?1 WHERE device=?2 AND host='h' AND action='a'",
                    (reason, a.device.as_str()),
                )
                .unwrap();
            } else {
                assert!(settle(&c, key, "dispatching", "observed", None).unwrap());
            }
            let out = finalize_unknown(&c, key, ReceiptReason::Unconfirmed).unwrap();
            if target_phase == "observed" {
                assert_eq!(out, "observed");
                assert_eq!(phase(&c, key).unwrap(), "observed");
            } else {
                assert_eq!(out, "unknown");
                assert_eq!(phase(&c, key).unwrap(), "unknown");
            }
        }
    }

    #[test]
    fn agy_r2_t18_finalize_unknown_release_is_atomic_and_keeps_block_on_failure() {
        let c = Connection::open_in_memory().unwrap();
        schema::init(&c).unwrap();
        let a = NewAction {
            device: device_key("dev"),
            device_name: "test".into(),
            host: "h".into(),
            action: "a".into(),
            session: "card".into(),
            scope: digest("scope", &[]),
            view: digest("view", &[]),
            kind: "send".into(),
            fingerprint: digest("request", &[]),
            phase: "reserved".into(),
            created_ms: 1,
        };
        let key = (a.device.as_str(), "h", "a");
        reserve(&c, &a).unwrap();
        assert!(settle(&c, key, "reserved", "dispatching", None).unwrap());
        ensure_lane(&c, &a).unwrap();
        c.execute(
            "UPDATE agy_lanes SET waiting_device=?1, waiting_action='a' WHERE host='h'",
            [a.device.as_str()],
        )
        .unwrap();
        // 写入失败（审计触发器阻止）：未观察到的 dispatching 降级与 lane 释放同事务，
        // 状态与 lane 都不变，仍保留阻断。
        c.execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON write_audit BEGIN SELECT RAISE(ABORT,'blocked'); END;",
        )
        .unwrap();
        assert!(
            finalize_unknown_release(&c, key, ReceiptReason::Unconfirmed, &a.device, "h", "a")
                .is_err()
        );
        assert_eq!(phase(&c, key).unwrap(), "dispatching");
        assert!(c
            .query_row(
                "SELECT waiting_action IS NOT NULL FROM agy_lanes WHERE host='h'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        c.execute_batch("DROP TRIGGER fail").unwrap();
        // 未观察到输入的 dispatching 在最终结算时降为 unknown 并释放等待闸。
        assert_eq!(
            finalize_unknown_release(&c, key, ReceiptReason::Unconfirmed, &a.device, "h", "a")
                .unwrap(),
            "unknown"
        );
        assert!(c
            .query_row(
                "SELECT waiting_action IS NULL FROM agy_lanes WHERE host='h'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        // 已 observed 的业务证据保留，仅释放本动作等待闸，不降级为 unknown。
        c.execute("UPDATE agy_actions SET phase='observed', reason=NULL", [])
            .unwrap();
        c.execute(
            "UPDATE agy_lanes SET waiting_device=?1, waiting_action='a' WHERE host='h'",
            [a.device.as_str()],
        )
        .unwrap();
        assert_eq!(
            finalize_unknown_release(&c, key, ReceiptReason::Unconfirmed, &a.device, "h", "a")
                .unwrap(),
            "observed"
        );
        assert!(c
            .query_row(
                "SELECT waiting_action IS NULL FROM agy_lanes WHERE host='h'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
    }

    #[test]
    fn agy_r2_t18_observed_reconcile_handles_awaiting_submit_and_timeout() {
        // awaitingSubmit 的 dispatching 仍可被观察核对；expired 时 observed 降为 unknown。
        let dir = tempfile::tempdir().unwrap();
        let c = Connection::open_in_memory().unwrap();
        schema::init(&c).unwrap();
        let a = NewAction {
            device: device_key("dev"),
            device_name: "test".into(),
            host: "h".into(),
            action: "a".into(),
            session: "card".into(),
            scope: digest("scope", &[]),
            view: digest("view", &[]),
            kind: "send".into(),
            fingerprint: digest("request", &[]),
            phase: "reserved".into(),
            created_ms: 1,
        };
        let key = (a.device.as_str(), "h", "a");
        reserve(&c, &a).unwrap();
        let t = Target {
            dir: dir.path(),
            root: "root",
            form: ProcessForm::Cli,
            scope: &a.scope,
            view: &a.view,
        };
        let file = dir.path().join("brain/root").join(transcript::LOG);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let old =
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"old\"}\n";
        std::fs::write(&file, old).unwrap();
        assert!(begin_if(&c, key, &t, true, |_| Ok(true)).unwrap());
        assert_eq!(readable_phase(&c, key).unwrap(), "checking");
        let new_row =
            "{\"step_index\":1,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"content\":\"ping\"}\n";
        std::fs::write(&file, format!("{old}{new_row}")).unwrap();
        let body = digest("dev-body", &["ping"]);
        // 真实阶段仍是 dispatching（awaitingSubmit），可观察为 observed。
        let out = reconcile_observed(&c, key, &t, &body, false, || true).unwrap();
        assert_eq!(out, "observed");
        // 已 observed 的业务证据不因超时或后续瞬时读取失败被降级抹去。
        let out = reconcile_observed(&c, key, &t, &body, true, || true).unwrap();
        assert_eq!(out, "observed");
        let out = reconcile_observed(&c, key, &t, &body, false, || false).unwrap();
        assert_eq!(out, "observed");
        // unknown 动作可由只读核对确认正式输入后回到 observed（不死路），供人工确认。
        assert!(settle(&c, key, "observed", "unknown", None).unwrap());
        let out = reconcile_observed(&c, key, &t, &body, false, || true).unwrap();
        assert_eq!(out, "observed");

        // 本次证据确认（1 匹配）返回 confirmed=true；旧 observed 但本次 0 匹配返回 false。
        let dir2 = tempfile::tempdir().unwrap();
        let c2 = Connection::open_in_memory().unwrap();
        schema::init(&c2).unwrap();
        let a2 = NewAction {
            device: device_key("dev2"),
            device_name: "test".into(),
            host: "h".into(),
            action: "a".into(),
            session: "card".into(),
            scope: digest("scope", &[]),
            view: digest("view", &[]),
            kind: "send".into(),
            fingerprint: digest("request", &[]),
            phase: "reserved".into(),
            created_ms: 1,
        };
        let key2 = (a2.device.as_str(), "h", "a");
        reserve(&c2, &a2).unwrap();
        let t2 = Target {
            dir: dir2.path(),
            root: "root",
            form: ProcessForm::Cli,
            scope: &a2.scope,
            view: &a2.view,
        };
        let file2 = dir2.path().join("brain/root").join(transcript::LOG);
        std::fs::create_dir_all(file2.parent().unwrap()).unwrap();
        std::fs::write(&file2, old).unwrap();
        assert!(begin_if(&c2, key2, &t2, true, |_| Ok(true)).unwrap());
        std::fs::write(&file2, format!("{old}{new_row}")).unwrap();
        let confirmed = reconcile_observed_evidence(&c2, key2, &t2, &body, false, || true).unwrap();
        assert_eq!(confirmed.phase, "observed");
        assert!(confirmed.confirmed);
        // 账本仍为 observed，但本次有效快照零匹配：confirmed=false，阶段保持 observed。
        std::fs::write(&file2, old).unwrap();
        let zero = reconcile_observed_evidence(&c2, key2, &t2, &body, false, || true).unwrap();
        assert_eq!(zero.phase, "observed");
        assert!(!zero.confirmed);
        // 账本 observed 在目标短暂失效时保持 observed（证据不抹去），本次 confirmed=false。
        let stale = reconcile_observed_evidence(&c2, key2, &t2, &body, false, || false).unwrap();
        assert_eq!(stale.phase, "observed");
        assert!(!stale.confirmed);
        // 取证确认后、放闸前并发降为 unknown：放闸事务拒绝释放。
        ensure_lane(&c2, &a2).unwrap();
        c2.execute(
            "UPDATE agy_lanes SET waiting_device=?1, waiting_action='a' WHERE host='h'",
            [a2.device.as_str()],
        )
        .unwrap();
        assert!(settle(&c2, key2, "observed", "unknown", None).unwrap());
        assert!(!finalize_observed_release(&c2, key2, &a2.device, "h", "a").unwrap());
        assert!(c2
            .query_row(
                "SELECT waiting_action IS NOT NULL FROM agy_lanes WHERE host='h'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
    }
}
