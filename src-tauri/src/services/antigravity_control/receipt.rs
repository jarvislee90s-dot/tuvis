//! 只读核销。正式关联只能由已核实的同实例适配器提供，不能从请求或正文推断。
use crate::{
    database::dao::antigravity_control::{
        digest, phase, settle_tx, unknown_tx, ActionKey, ReceiptReason,
    },
    monitor::antigravity::transcript,
    session::ProcessForm,
};
use rusqlite::{params, Connection, Result, Transaction, TransactionBehavior};
use std::{io::Read, path::Path};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    NotSent,
    Accepted,
    Applied,
    Unknown,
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
#[derive(PartialEq, Eq)]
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

fn read(t: &Target<'_>) -> Option<(String, String)> {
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
    let Some((id, text)) = read(t) else {
        return Ok(false);
    };
    if rows(t, &text, 0, &[]).is_none() {
        return Ok(false);
    }
    let prefix = digest("prefix", &[&text]);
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
                id,
                text.len() as i64,
                prefix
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
