//! 桌面共享服务设置。文件所有权不授予任何运行中会话的控制权。
use crate::{
    database::connection::DB,
    monitor::antigravity::statusline::{parse_json_strict, statusline_config_path, SETTINGS_LOCK},
    services::{antigravity_quota::VerifiedCli, mcp::antigravity as files},
};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs, path::Path};

use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "macos")]
mod atomic;

static CONTROL_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 运行中绑定需在派发前复核这一代际，不能从配置推断写资格。
pub(crate) fn control_epoch() -> u64 {
    CONTROL_EPOCH.load(Ordering::SeqCst)
}

pub(crate) const KEY: &str = "antigravity.shared.v1";
const FAILED: &str = "unavailable";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Serialize)]
pub struct SharedView {
    pub(crate) mode: String,
    pub(crate) revision: String,
    pub(crate) owned: bool,
    pub(crate) supported: bool,
}

#[derive(Serialize, Deserialize, Clone)]
struct Entry {
    original: Option<String>,
    written: String,
    revision: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    active: Option<Entry>,
    pending: Option<Entry>,
}

fn valid(mode: &str) -> bool {
    matches!(mode, "off" | "attach" | "auto-start")
}

fn patch_mode(v: &Value, mode: &str) -> Option<Value> {
    if !valid(mode) {
        return None;
    }
    let mut copy = v.clone();
    copy.as_object_mut()?
        .insert("sharedServer".into(), json!(mode));
    Some(copy)
}

fn inspect(path: &Path) -> Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(FAILED),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(FAILED);
        }
    }
    if meta.is_symlink() {
        return Err(FAILED);
    }
    Ok(Some(meta))
}

fn parents(home: &Path, create: bool) -> Result<()> {
    let path = statusline_config_path(home);
    for dir in [home, &home.join(".gemini"), path.parent().ok_or(FAILED)?] {
        if create && dir != home && inspect(dir)?.is_none() {
            fs::create_dir(dir).map_err(|_| FAILED)?;
        }
        match inspect(dir)? {
            Some(m) if m.is_dir() => (),
            None if !create && dir != home => (),
            _ => return Err(FAILED),
        }
    }
    Ok(())
}

struct Snapshot {
    doc: Value,
    mode: Option<String>,
    revision: String,
    permissions: Option<fs::Permissions>,
    strict: bool,
}

fn snapshot(home: &Path) -> Result<Snapshot> {
    parents(home, false)?;
    let path = statusline_config_path(home);
    let Some(meta) = inspect(&path)? else {
        return Ok(Snapshot {
            doc: json!({}),
            mode: None,
            revision: "missing".into(),
            permissions: None,
            strict: true,
        });
    };
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return Err(FAILED);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(FAILED);
        }
    }
    #[cfg(target_os = "macos")]
    let (bytes, revision) = atomic::read(home, &meta)?;
    #[cfg(not(target_os = "macos"))]
    let bytes = fs::read(path).map_err(|_| FAILED)?;
    #[cfg(not(target_os = "macos"))]
    let revision = files::sha256_hex(&bytes);
    // 与状态行读取兼容。修订使用原字节，仅在解析时剥离单个 UTF-8 BOM。
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let text = std::str::from_utf8(json).map_err(|_| FAILED)?;
    // 共享档位写入不得把含重复键的歧义文档折叠后覆盖；只读诊断仍按既有解析。
    let (doc, strict) = match parse_json_strict(text) {
        Ok(doc) => (doc, true),
        Err(_) => (serde_json::from_str(text).map_err(|_| FAILED)?, false),
    };
    let mode = match doc.as_object().ok_or(FAILED)?.get("sharedServer") {
        None => None,
        Some(Value::String(mode)) if valid(mode) => Some(mode.clone()),
        _ => return Err(FAILED),
    };
    Ok(Snapshot {
        doc,
        mode,
        revision,
        permissions: Some(meta.permissions()),
        strict,
    })
}

fn persist(conn: &Connection, journal: Journal) -> Result<()> {
    let value = serde_json::to_string(&journal).map_err(|_| FAILED)?;
    let rows = conn
        .execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES (?1,?2)",
            [KEY, &value],
        )
        .map_err(|_| FAILED)?;
    if rows != 1 {
        return Err(FAILED);
    }
    Ok(())
}

/// 同一个安全文件快照给出共享档位、默认多会话设置与修订，不读用户的其它配置文件。
pub(crate) fn launch_settings(home: &Path) -> Result<(String, bool, String)> {
    let s = snapshot(home)?;
    let multi = match s.doc.get("agentViewOnStart") {
        None => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err(FAILED),
    };
    Ok((s.mode.unwrap_or_else(|| "unset".into()), multi, s.revision))
}

pub(crate) fn mode_and_revision_in(home: &Path) -> Result<(String, String)> {
    let s = snapshot(home)?;
    Ok((s.mode.unwrap_or_else(|| "unset".into()), s.revision))
}

pub(crate) fn file_revision_in(home: &Path) -> Result<String> {
    Ok(snapshot(home)?.revision)
}

fn load(conn: &Connection, file: &Snapshot) -> Result<Option<Entry>> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key=?1", [KEY], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|_| FAILED)?;
    let Some(raw) = raw else { return Ok(None) };
    let journal: Journal = serde_json::from_str(&raw).map_err(|_| FAILED)?;
    let entry = journal
        .pending
        .filter(|e| e.revision == file.revision)
        .or(journal.active);
    Ok(entry.filter(|e| {
        e.revision == file.revision
            && file.mode.as_ref() == Some(&e.written)
            && e.original.as_deref().is_none_or(valid)
    }))
}

fn view(file: Snapshot, owned: bool) -> SharedView {
    SharedView {
        mode: file.mode.unwrap_or_else(|| "unset".into()),
        revision: file.revision,
        owned,
        supported: cfg!(any(target_os = "macos", windows)),
    }
}

enum JournalDb<'a> {
    Shared(&'a std::sync::Mutex<Connection>),
    #[cfg(test)]
    Direct(&'a Connection),
}
impl JournalDb<'_> {
    fn with<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        match self {
            Self::Shared(db) => {
                #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
                crate::r6_harness::journal_wait();
                let conn = db.lock().map_err(|_| FAILED)?;
                f(&conn)
            }
            #[cfg(test)]
            Self::Direct(conn) => f(conn),
        }
    }
}
#[cfg(test)]
pub(crate) fn apply_test(
    conn: &Connection,
    home: &Path,
    change: Option<(&str, &str)>,
) -> Result<SharedView> {
    apply_db(JournalDb::Direct(conn), home, change)
}
#[cfg(test)]
fn apply(conn: &Connection, home: &Path, change: Option<(&str, &str)>) -> Result<SharedView> {
    apply_db(JournalDb::Direct(conn), home, change)
}
enum RestoreTarget {
    /// 找到可恢复的归属记录。
    Entry(Entry),
    /// 没有 Tuvis 写入共享的记录（用户自己的共享设置）：不改动共享文件，仅关闭接管信号。
    KeepUserShared,
    /// 有归属记录但用户已把 sharedServer 改成其他档位：拒绝覆盖。
    Conflict,
}

fn load_for_restore(conn: &Connection, file: &Snapshot) -> Result<RestoreTarget> {
    if let Some(entry) = load(conn, file)? {
        return Ok(RestoreTarget::Entry(entry));
    }
    let raw: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key=?1", [KEY], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|_| FAILED)?;
    let Some(raw) = raw else {
        return Ok(RestoreTarget::KeepUserShared);
    };
    let journal: Journal = serde_json::from_str(&raw).map_err(|_| FAILED)?;
    let Some(entry) = journal.active else {
        return Ok(RestoreTarget::KeepUserShared);
    };
    if file.mode.as_ref() == Some(&entry.written) && entry.original.as_deref().is_none_or(valid) {
        Ok(RestoreTarget::Entry(entry))
    } else {
        Ok(RestoreTarget::Conflict)
    }
}

fn apply_db(db: JournalDb<'_>, home: &Path, change: Option<(&str, &str)>) -> Result<SharedView> {
    let file = snapshot(home)?;
    let restore_requested = change.is_some_and(|(_, mode)| mode == "restore");
    let mut keep_user_shared = false;
    let active = if restore_requested {
        match db.with(|conn| load_for_restore(conn, &file))? {
            RestoreTarget::Entry(entry) => Some(entry),
            RestoreTarget::KeepUserShared => {
                keep_user_shared = true;
                None
            }
            RestoreTarget::Conflict => return Err("stale"),
        }
    } else {
        db.with(|conn| load(conn, &file))?
    };
    let Some((expected, mode)) = change else {
        return Ok(view(file, active.is_some()));
    };
    if expected != file.revision {
        return Err("stale");
    }
    let restore = mode == "restore";
    if keep_user_shared {
        return Ok(view(file, false));
    }
    let mut doc = file.doc.clone();
    if restore {
        let entry = active.as_ref().ok_or("stale")?;
        if let Some(old) = &entry.original {
            doc = patch_mode(&doc, old).ok_or(FAILED)?;
        } else {
            doc.as_object_mut().ok_or(FAILED)?.remove("sharedServer");
        }
    } else {
        if file.mode.as_deref() == Some(mode) {
            return Ok(view(file, active.is_some()));
        }
        doc = patch_mode(&doc, mode).ok_or("invalid")?;
    }
    if !file.strict {
        return Err(FAILED);
    }
    if file
        .permissions
        .as_ref()
        .is_some_and(fs::Permissions::readonly)
    {
        return Err(FAILED);
    }
    let bytes = serde_json::to_vec_pretty(&doc).map_err(|_| FAILED)?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err(FAILED);
    }
    #[cfg(windows)]
    {
        // Windows：文件锁 + 锁内按 before 比较 + 临时文件 rename（与状态行写入同一机制）。
        CONTROL_EPOCH.fetch_add(1, Ordering::SeqCst);
        let revision = files::sha256_hex(&bytes);
        let pending = (!restore).then(|| Entry {
            original: active
                .as_ref()
                .map(|e| e.original.clone())
                .unwrap_or(file.mode),
            written: mode.into(),
            revision: revision.clone(),
        });
        db.with(|conn| {
            persist(
                conn,
                Journal {
                    active: active.clone(),
                    pending: pending.clone(),
                },
            )
        })?;
        crate::monitor::antigravity::statusline::write_config_pretty(
            &statusline_config_path(home),
            &file.doc,
            &doc,
        )
        .map_err(|_| FAILED)?;
        let after = snapshot(home)?;
        if after.revision != revision {
            return Err("stale");
        }
        db.with(|conn| {
            persist(
                conn,
                Journal {
                    active: pending,
                    pending: None,
                },
            )
        })?;
        return Ok(view(after, !restore));
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    return Err("unsupported");
    #[cfg(target_os = "macos")]
    {
        CONTROL_EPOCH.fetch_add(1, Ordering::SeqCst);
        let staged = atomic::Stage::prepare(home, expected, &bytes, file.permissions)?;
        let revision = staged.revision.clone();
        let pending = (!restore).then(|| Entry {
            original: active
                .as_ref()
                .map(|e| e.original.clone())
                .unwrap_or(file.mode),
            written: mode.into(),
            revision: revision.clone(),
        });

        // 先保存可恢复依据。文件成功而最后落库失败时，只接受完全匹配的候选修订。
        db.with(|conn| {
            persist(
                conn,
                Journal {
                    active: active.clone(),
                    pending: pending.clone(),
                },
            )
        })?;
        // 出错时保留两份候选。只有读回的精确代际可以认领，不能假设补偿已完成。
        staged.publish(home)?;
        let after = snapshot(home)?;
        if after.revision != revision {
            return Err("stale");
        }
        db.with(|conn| {
            persist(
                conn,
                Journal {
                    active: pending,
                    pending: None,
                },
            )
        })?;
        Ok(view(after, !restore))
    }
}

/// 由状态行写入回调调用，SETTINGS_LOCK 已持有。与共享设置保持相同的锁顺序。
pub(crate) fn write_statusline(
    path: &Path,
    before: &Value,
    doc: &Value,
) -> std::result::Result<(), String> {
    invalidate_control().map_err(str::to_owned)?;
    #[cfg(target_os = "macos")]
    if before
        .get("sharedServer")
        .and_then(Value::as_str)
        .is_some_and(valid)
    {
        let home = dirs::home_dir().ok_or(FAILED)?;
        if path != statusline_config_path(&home) {
            return Err(FAILED.into());
        }
        return statusline_db(JournalDb::Shared(&DB), &home, before, doc).map_err(str::to_owned);
    }
    crate::monitor::antigravity::statusline::write_config_pretty(path, before, doc)
}

#[cfg(target_os = "macos")]
#[cfg(test)]
fn statusline_in(conn: &Connection, home: &Path, before: &Value, doc: &Value) -> Result<()> {
    statusline_db(JournalDb::Direct(conn), home, before, doc)
}
#[cfg(target_os = "macos")]
fn statusline_db(db: JournalDb<'_>, home: &Path, before: &Value, doc: &Value) -> Result<()> {
    let file = snapshot(home)?;
    if !file.strict {
        return Err(FAILED);
    }
    let mut expected = before.clone();
    let obj = expected.as_object_mut().ok_or(FAILED)?;
    if let Some(line) = doc.get("statusLine") {
        obj.insert("statusLine".into(), line.clone());
    } else {
        obj.remove("statusLine");
    }
    if file.doc != *before
        || expected != *doc
        || file
            .permissions
            .as_ref()
            .is_some_and(fs::Permissions::readonly)
    {
        return Err("stale");
    }
    let active = db.with(|conn| load(conn, &file))?;
    let bytes = serde_json::to_vec_pretty(doc).map_err(|_| FAILED)?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err(FAILED);
    }
    let staged = atomic::Stage::prepare(home, &file.revision, &bytes, file.permissions)?;
    let revision = staged.revision.clone();
    let pending = active.clone().map(|mut e| {
        e.revision = revision.clone();
        e
    });
    if active.is_some() {
        db.with(|conn| {
            persist(
                conn,
                Journal {
                    active,
                    pending: pending.clone(),
                },
            )
        })?;
    }
    staged.publish(home)?;
    if snapshot(home)?.revision != revision {
        return Err("stale");
    }
    if pending.is_some() {
        db.with(|conn| {
            persist(
                conn,
                Journal {
                    active: pending,
                    pending: None,
                },
            )
        })?;
    }
    Ok(())
}

/// 只读当前配置文件的共享服务档位（不访问数据库，供诊断前置检查）。
pub(crate) fn read_mode_in(home: &Path) -> Result<String> {
    Ok(snapshot(home)?.mode.unwrap_or_else(|| "unset".into()))
}

pub(crate) fn access(change: Option<(&str, &str, Option<&VerifiedCli>)>) -> Result<SharedView> {
    let home = dirs::home_dir().ok_or(FAILED)?;
    let _guard = SETTINGS_LOCK.lock().map_err(|_| FAILED)?;
    if let Some((_, mode, cli)) = change {
        if mode != "restore"
            && (!cfg!(any(target_os = "macos", windows))
                || !cli.is_some_and(VerifiedCli::still_current))
        {
            return Err("unsupported");
        }
    }
    if change.is_some() {
        invalidate_control()?;
    }
    apply_db(
        JournalDb::Shared(&DB),
        &home,
        change.map(|(expected, mode, _)| (expected, mode)),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agy_p4_t03_preserve() {
        let doc = serde_json::json!({"statusLine":{"command":"mine"},"other":7});
        let changed = patch_mode(&doc, "auto-start").unwrap();
        assert_eq!(changed["statusLine"], doc["statusLine"]);
        assert_eq!(changed["other"], 7);
        assert!(patch_mode(&doc, "force").is_none());
    }
    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .unwrap();
        conn
    }
    #[test]
    #[cfg(target_os = "macos")]
    fn agy_p4_t03_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = db();
        let mut v = apply(&conn, home, None).unwrap();
        assert!(!home.join(".gemini").exists());
        assert_eq!(v.mode, "unset");
        for mode in ["off", "attach", "auto-start", "restore"] {
            v = apply(&conn, home, Some((&v.revision, mode))).unwrap();
            let actual = apply(&conn, home, None).unwrap();
            assert_eq!(actual.mode, if mode == "restore" { "unset" } else { mode });
            assert_eq!(actual.owned, mode != "restore");
        }
    }
    #[test]
    #[cfg(target_os = "macos")]
    fn agy_p4_t03_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = db();
        parents(home, true).unwrap();
        let path = statusline_config_path(home);
        fs::write(
            &path,
            r#"{"sharedServer":"attach","statusLine":{"command":"mine"}}"#,
        )
        .unwrap();
        let v = apply(&conn, home, None).unwrap();
        assert!(
            !apply(&conn, home, Some((&v.revision, "attach")))
                .unwrap()
                .owned
        );
        let v = apply(&conn, home, Some((&v.revision, "off"))).unwrap();
        let restored = apply(&conn, home, Some((&v.revision, "restore"))).unwrap();
        assert_eq!(restored.mode, "attach");
        assert_eq!(snapshot(home).unwrap().doc["statusLine"]["command"], "mine");
        let v = apply(&conn, home, Some((&restored.revision, "off"))).unwrap();
        for raw in [
            r#"{"sharedServer":"auto-start"}"#,
            r#"{"sharedServer":"invalid"}"#,
            "{",
            "[]",
        ] {
            fs::write(&path, raw).unwrap();
            assert!(apply(&conn, home, Some((&v.revision, "restore"))).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        }
    }
    #[cfg(unix)]
    #[test]
    fn agy_p4_t03_links() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = db();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), home.join(".gemini")).unwrap();
        assert!(apply(&conn, home, Some(("missing", "attach"))).is_err());
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    }
    #[test]
    fn agy_p4_t03_ignored_journal_never_writes() {
        let dir = tempfile::tempdir().unwrap();
        let conn = db();
        conn.execute_batch(
            "CREATE TRIGGER skip BEFORE INSERT ON settings BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
        assert!(apply(&conn, dir.path(), Some(("missing", "attach"))).is_err());
        assert!(!statusline_config_path(dir.path()).exists());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn agy_p4_t03_recovers_final_db_failure() {
        let dir = tempfile::tempdir().unwrap();
        let conn = db();
        conn.execute_batch("CREATE TRIGGER skip BEFORE INSERT ON settings WHEN EXISTS (SELECT 1 FROM settings) BEGIN SELECT RAISE(IGNORE); END;").unwrap();
        let epoch = control_epoch();
        assert!(apply(&conn, dir.path(), Some(("missing", "attach"))).is_err());
        assert!(control_epoch() > epoch);
        let v = apply(&conn, dir.path(), None).unwrap();
        assert!(v.owned);
        conn.execute_batch("DROP TRIGGER skip").unwrap();
        apply(&conn, dir.path(), Some((&v.revision, "restore"))).unwrap();
        assert!(!apply(&conn, dir.path(), None).unwrap().owned);
    }
    #[test]
    fn agy_p4_t03_no_generic_overwrite() {
        assert!(crate::commands::settings::set_setting(KEY.into(), "{}".into()).is_err());
    }
    #[test]
    #[cfg(target_os = "macos")]
    fn agy_p4_t03_external_field_and_stale_revision() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = db();
        let v = apply(&conn, home, Some(("missing", "attach"))).unwrap();
        let path = statusline_config_path(home);
        fs::write(&path, r#"{"sharedServer":"off","custom":42}"#).unwrap();
        let changed = apply(&conn, home, None).unwrap();
        assert!(!changed.owned);
        assert!(apply(&conn, home, Some((&changed.revision, "restore"))).is_err());
        assert!(apply(&conn, home, Some((&v.revision, "auto-start"))).is_err());
        assert_eq!(
            snapshot(home).unwrap().doc,
            json!({"sharedServer":"off","custom":42})
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn agy_r4_restore_preserves_user_fields_when_shared_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = db();
        let v = apply(&conn, home, Some(("missing", "auto-start"))).unwrap();
        assert_eq!(v.mode, "auto-start");
        assert!(v.owned);
        assert_eq!(v.revision, apply(&conn, home, None).unwrap().revision);

        // 外部仅新增非共享字段，sharedServer 仍等于 active.written = "auto-start"。
        let path = statusline_config_path(home);
        let mut doc = snapshot(home).unwrap().doc;
        doc.as_object_mut()
            .unwrap()
            .insert("custom".into(), json!(42));
        fs::write(&path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();

        let cur = apply(&conn, home, None).unwrap();
        assert_eq!(cur.mode, "auto-start");
        assert_ne!(cur.revision, v.revision, "revision must have changed");

        // 恢复原设置：sharedServer 恢复为 original（移除），用户自定义字段保留。
        let restored = apply(&conn, home, Some((&cur.revision, "restore"))).unwrap();
        assert_eq!(restored.mode, "unset");
        assert!(!restored.owned);
        let after = snapshot(home).unwrap().doc;
        assert_eq!(after.get("sharedServer"), None);
        assert_eq!(after["custom"], json!(42));

        // 反例契约：用户把 sharedServer 改成别的档位（active.written=attach → off）仍拒绝恢复。
        let v2 = apply(&conn, home, Some((&restored.revision, "attach"))).unwrap();
        assert_eq!(v2.mode, "attach");
        fs::write(&path, r#"{"sharedServer":"off","custom":42}"#).unwrap();
        let changed = apply(&conn, home, None).unwrap();
        assert!(
            !changed.owned,
            "user-changed sharedServer must not be owned"
        );
        assert!(apply(&conn, home, Some((&changed.revision, "restore"))).is_err());
        assert_eq!(snapshot(home).unwrap().mode.as_deref(), Some("off"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn agy_r4_statusline_install_keeps_shared_owned_and_restorable() {
        use crate::monitor::antigravity::statusline as sl;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = db();
        // 原配置已有 sharedServer=off（original=Some("off")）。
        fs::create_dir_all(statusline_config_path(home).parent().unwrap()).unwrap();
        fs::write(statusline_config_path(home), r#"{"sharedServer":"off"}"#).unwrap();
        let v = apply(&conn, home, None).unwrap();
        assert_eq!(v.mode, "off");
        assert!(!v.owned);
        let v = apply(&conn, home, Some((&v.revision, "auto-start"))).unwrap();
        assert_eq!(v.mode, "auto-start");
        assert!(v.owned);

        // 安装托管状态行经同步 journal revision 的入口：shared 归属保持 true 且可恢复。
        let helper = home.join("helper");
        let save = |_: &Path, old: &Value, new: &Value| {
            statusline_in(&conn, home, old, new).map_err(str::to_owned)
        };
        sl::install_statusline_with_writer(&statusline_config_path(home), &helper, false, save)
            .unwrap();
        let after_sl = apply(&conn, home, None).unwrap();
        assert_eq!(after_sl.mode, "auto-start");
        assert!(after_sl.owned, "statusLine sync keeps shared ownership");

        let restored = apply(&conn, home, Some((&after_sl.revision, "restore"))).unwrap();
        assert_eq!(restored.mode, "off");
        assert!(!restored.owned);
        assert_eq!(
            snapshot(home).unwrap().doc["sharedServer"],
            json!("off"),
            "original sharedServer=off must be restored"
        );

        // 再来一轮：状态行经未同步 journal 的外部方式写入（如旧版 inline SQL / write_config_pretty），
        // revision 与 active.revision 不一致，但 sharedServer 仍等于 active.written，应仍可恢复。
        let v2 = apply(&conn, home, Some((&restored.revision, "auto-start"))).unwrap();
        assert_eq!(v2.mode, "auto-start");
        assert!(v2.owned);
        let path = statusline_config_path(home);
        let mut external_doc = snapshot(home).unwrap().doc;
        external_doc["statusLine"] =
            json!({ "command": helper.to_string_lossy(), "stack_with_default": true });
        fs::write(&path, serde_json::to_vec_pretty(&external_doc).unwrap()).unwrap();

        let cur = apply(&conn, home, None).unwrap();
        assert_eq!(cur.mode, "auto-start");
        assert_ne!(cur.revision, v2.revision, "external write changes revision");
        let restored2 = apply(&conn, home, Some((&cur.revision, "restore"))).unwrap();
        assert_eq!(restored2.mode, "off");
        assert_eq!(snapshot(home).unwrap().doc["sharedServer"], json!("off"));
    }

    #[test]
    fn agy_r6_t04_duplicate_root_keys_read_and_same_mode_are_stable() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = db();
        parents(home, true).unwrap();
        let path = statusline_config_path(home);
        let raw = br#"{"sharedServer":"off","theme":"dark","theme":"light"}"#;
        fs::write(&path, raw).unwrap();
        let file = snapshot(home).unwrap();
        assert!(!file.strict);
        assert_eq!(file.mode.as_deref(), Some("off"));

        let read = apply(&conn, home, None).unwrap();
        assert_eq!(read.mode, "off");
        assert!(!read.owned);
        assert_eq!(fs::read(&path).unwrap(), raw);

        let same = apply(&conn, home, Some((&read.revision, "off"))).unwrap();
        assert_eq!(same.mode, "off");
        assert_eq!(same.revision, read.revision);
        assert_eq!(fs::read(&path).unwrap(), raw);

        let journal_raw = || -> Option<String> {
            conn.query_row("SELECT value FROM settings WHERE key=?1", [KEY], |row| {
                row.get(0)
            })
            .optional()
            .unwrap()
        };
        assert!(journal_raw().is_none());
        assert!(apply(&conn, home, Some((&read.revision, "attach"))).is_err());
        assert_eq!(fs::read(&path).unwrap(), raw);
        assert!(
            journal_raw().is_none(),
            "failed write must not persist journal"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn agy_r6_t04_statusline_db_rejects_duplicate_root_keys() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = db();
        parents(home, true).unwrap();
        let path = statusline_config_path(home);
        let raw = br#"{"sharedServer":"off","theme":"dark","theme":"light"}"#;
        fs::write(&path, raw).unwrap();
        let file = snapshot(home).unwrap();
        assert!(!file.strict);
        let mut doc = file.doc.clone();
        doc["statusLine"] = json!({"command": "test-helper", "stack_with_default": true});
        assert!(statusline_in(&conn, home, &file.doc, &doc).is_err());
        assert_eq!(fs::read(&path).unwrap(), raw);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM settings", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[cfg(test)]
thread_local! {
    static AT_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static AFTER_PUBLISH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static BEFORE_PUBLISH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn before_publish() {
    if let Some(hook) = BEFORE_PUBLISH.with(|slot| slot.take()) {
        hook();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod races {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    fn fixture() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL)")
            .unwrap();
        apply(&conn, dir.path(), Some(("missing", "attach"))).unwrap();
        (dir, conn)
    }
    #[test]
    fn agy_p4_t29_publish_releases_database() {
        let (dir, conn) = fixture();
        let db = std::sync::Arc::new(std::sync::Mutex::new(conn));
        for status in [false, true] {
            let probe = db.clone();
            BEFORE_PUBLISH.with(|hook| {
                hook.replace(Some(Box::new(move || {
                    std::thread::spawn(move || assert!(probe.try_lock().is_ok()))
                        .join()
                        .unwrap();
                })))
            });
            let file = snapshot(dir.path()).unwrap();
            if status {
                let mut doc = file.doc.clone();
                doc["statusLine"] = json!({"command":"test"});
                statusline_db(JournalDb::Shared(&db), dir.path(), &file.doc, &doc).unwrap();
            } else {
                apply_db(
                    JournalDb::Shared(&db),
                    dir.path(),
                    Some((&file.revision, "off")),
                )
                .unwrap();
            }
            assert!(BEFORE_PUBLISH.with(|hook| hook.borrow().is_none()));
        }
    }
    #[test]
    fn agy_p4_t03_rewrite() {
        let (dir, conn) = fixture();
        let home = dir.path();
        let path = statusline_config_path(home);
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, r#"{"sharedServer":"off"}"#).unwrap();
        assert!(!apply(&conn, home, None).unwrap().owned);
        fs::write(&path, bytes).unwrap();
        assert!(!apply(&conn, home, None).unwrap().owned);
    }
    #[test]
    fn agy_p4_t03_restore_failure() {
        let (dir, conn) = fixture();
        let home = dir.path();
        let path = statusline_config_path(home);
        let bytes = fs::read(&path).unwrap();
        let v = apply(&conn, home, None).unwrap();
        conn.execute_batch("CREATE TRIGGER skip BEFORE INSERT ON settings WHEN NEW.value LIKE '%\"active\":null%' BEGIN SELECT RAISE(IGNORE); END;").unwrap();
        assert!(apply(&conn, home, Some((&v.revision, "restore"))).is_err());
        assert_eq!(snapshot(home).unwrap().mode, None);
        fs::write(&path, bytes).unwrap();
        assert!(!apply(&conn, home, None).unwrap().owned);
    }
    #[test]
    fn agy_p4_t03_parent_swap() {
        let (dir, conn) = fixture();
        let home = dir.path();
        let path = statusline_config_path(home);
        let parent = path.parent().unwrap().to_owned();
        let saved = home.join("saved");
        let v = apply(&conn, home, None).unwrap();
        BEFORE_PUBLISH.with(|slot| {
            slot.replace(Some(Box::new(move || {
                fs::rename(&parent, &saved).unwrap();
                symlink(saved, parent).unwrap();
            })))
        });
        assert!(apply(&conn, home, Some((&v.revision, "off"))).is_err());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()["sharedServer"],
            "attach"
        );
    }
    #[test]
    fn agy_p4_t03_metadata_swap() {
        for link in [false, true] {
            let (dir, conn) = fixture();
            let home = dir.path();
            let path = statusline_config_path(home);
            let v = apply(&conn, home, None).unwrap();
            BEFORE_PUBLISH.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    if link {
                        fs::hard_link(&path, path.with_extension("other")).unwrap()
                    } else {
                        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap()
                    }
                })))
            });
            assert!(apply(&conn, home, Some((&v.revision, "off"))).is_err());
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(statusline_config_path(home)).unwrap())
                    .unwrap()["sharedServer"],
                "attach"
            );
        }
    }
    #[test]
    fn agy_p4_t03_exclusive_create() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT NOT NULL)")
            .unwrap();
        let path = statusline_config_path(home);
        let target = path.clone();
        BEFORE_PUBLISH.with(|slot| {
            slot.replace(Some(Box::new(move || {
                assert!(!target.exists());
                let tmp = fs::read_dir(target.parent().unwrap())
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                assert_eq!(
                    serde_json::from_slice::<Value>(&fs::read(tmp).unwrap()).unwrap()
                        ["sharedServer"],
                    "attach"
                );
                fs::write(target, b"{}").unwrap();
            })))
        });
        assert!(apply(&conn, home, Some(("missing", "attach"))).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{}");
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn agy_p4_t03_parent_swap_after_publish() {
        let (dir, conn) = fixture();
        let home = dir.path();
        let path = statusline_config_path(home);
        let parent = path.parent().unwrap().to_owned();
        let saved = home.join("saved");
        let v = apply(&conn, home, None).unwrap();
        AFTER_PUBLISH.with(|slot| {
            slot.replace(Some(Box::new(move || {
                fs::rename(&parent, &saved).unwrap();
                symlink(saved, parent).unwrap();
            })))
        });
        assert!(apply(&conn, home, Some((&v.revision, "off"))).is_err());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()["sharedServer"],
            "attach"
        );
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
    #[test]
    fn agy_p4_t03_last_instant_editor() {
        for link in [false, true] {
            let (dir, conn) = fixture();
            let home = dir.path();
            let path = statusline_config_path(home);
            let target = path.clone();
            let v = apply(&conn, home, None).unwrap();
            AT_RENAME.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    let tmp = target.with_extension("editor");
                    if link {
                        symlink("absent", &tmp).unwrap();
                    } else {
                        fs::write(&tmp, b"external").unwrap();
                    }
                    fs::rename(&tmp, &target).unwrap();
                })))
            });
            assert!(apply(&conn, home, Some((&v.revision, "off"))).is_err());
            if link {
                assert_eq!(fs::read_link(&path).unwrap(), Path::new("absent"));
            } else {
                assert_eq!(fs::read(&path).unwrap(), b"external");
            }
            assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        }
    }

    #[test]
    fn agy_p4_t03_last_instant_unknown() {
        let (dir, conn) = fixture();
        let home = dir.path();
        let path = statusline_config_path(home);
        let backup = home.join("moved");
        let v = apply(&conn, home, None).unwrap();
        AFTER_PUBLISH.with(|slot| {
            slot.replace(Some(Box::new(move || {
                let slot = fs::read_dir(path.parent().unwrap())
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| p != &path)
                    .unwrap();
                fs::rename(&slot, &backup).unwrap();
                fs::write(slot, b"replacement").unwrap();
            })))
        });
        assert!(apply(&conn, home, Some((&v.revision, "off"))).is_err());
        let now = apply(&conn, home, None).unwrap();
        assert_eq!(now.mode, "off");
        assert!(now.owned);
        apply(&conn, home, Some((&now.revision, "restore"))).unwrap();
        assert_eq!(snapshot(home).unwrap().mode, None);
        assert!(fs::read_dir(statusline_config_path(home).parent().unwrap())
            .unwrap()
            .any(|p| fs::read(p.unwrap().path()).unwrap() == b"replacement"));
    }

    #[test]
    fn agy_p4_t03_last_instant_statusline() {
        use crate::monitor::antigravity::statusline as sl;
        let (dir, conn) = fixture();
        let home = dir.path();
        let path = statusline_config_path(home);
        let helper = home.join("helper");
        let save = |_: &Path, old: &Value, new: &Value| {
            statusline_in(&conn, home, old, new).map_err(str::to_owned)
        };
        sl::install_statusline_with_writer(&path, &helper, false, save).unwrap();
        assert!(apply(&conn, home, None).unwrap().owned);
        sl::uninstall_statusline_with_writer(&path, &helper, save).unwrap();
        let v = apply(&conn, home, None).unwrap();
        assert!(v.owned);
        apply(&conn, home, Some((&v.revision, "restore"))).unwrap();
        assert_eq!(snapshot(home).unwrap().mode, None);
    }

    #[test]
    fn agy_p4_t03_statusline_cannot_claim_external() {
        use crate::monitor::antigravity::statusline as sl;
        let (dir, conn) = fixture();
        let home = dir.path();
        let path = statusline_config_path(home);
        let before = snapshot(home).unwrap();
        assert!(statusline_in(&conn, home, &before.doc, &json!({"sharedServer":"off"})).is_err());
        fs::write(&path, r#"{"sharedServer":"attach","other":17}"#).unwrap();
        let save = |_: &Path, old: &Value, new: &Value| {
            statusline_in(&conn, home, old, new).map_err(str::to_owned)
        };
        sl::install_statusline_with_writer(&path, &home.join("helper"), false, save).unwrap();
        assert!(!apply(&conn, home, None).unwrap().owned);
        assert_eq!(snapshot(home).unwrap().doc["other"], 17);
    }
    #[test]
    fn agy_p4_t03_statusline_bom() {
        use crate::monitor::antigravity::statusline as sl;
        for owned in [false, true] {
            let (dir, conn) = fixture();
            let home = dir.path();
            let path = statusline_config_path(home);
            let helper = home.join("helper");
            let save = |_: &Path, old: &Value, new: &Value| {
                statusline_in(&conn, home, old, new).map_err(str::to_owned)
            };
            for install in [true, false] {
                let mut bytes = b"\xef\xbb\xbf".to_vec();
                bytes.extend(fs::read(&path).unwrap());
                fs::write(&path, &bytes).unwrap();
                let (raw, revision) = atomic::read(home, &fs::metadata(&path).unwrap()).unwrap();
                assert_eq!(raw, bytes);
                if owned {
                    persist(
                        &conn,
                        Journal {
                            active: Some(Entry {
                                original: None,
                                written: "attach".into(),
                                revision,
                            }),
                            pending: None,
                        },
                    )
                    .unwrap();
                }
                if install {
                    sl::install_statusline_with_writer(&path, &helper, false, save).unwrap();
                } else {
                    assert!(sl::uninstall_statusline_with_writer(&path, &helper, save).unwrap());
                }
                let v = apply(&conn, home, None).unwrap();
                assert_eq!(v.mode, "attach");
                assert_eq!(v.owned, owned);
                assert_eq!(
                    snapshot(home).unwrap().doc.get("statusLine").is_some(),
                    install
                );
            }
            fs::write(&path, b"\xef\xbb\xbf\xef\xbb\xbf{}").unwrap();
            assert!(snapshot(home).is_err());
        }
    }
}

#[test]
fn agy_p4_t29_journal_lock_only_during_db_access() {
    let db = std::sync::Mutex::new(Connection::open_in_memory().unwrap());
    let source = JournalDb::Shared(&db);
    source
        .with(|_| {
            assert!(db.try_lock().is_err());
            Ok(())
        })
        .unwrap();
    assert!(db.try_lock().is_ok());
}

pub(crate) fn invalidate_control() -> Result<()> {
    let _launch_gate = super::transport::lock_launch_gate();
    CONTROL_EPOCH.fetch_add(1, Ordering::SeqCst);
    crate::remote::antigravity_control::runtime::invalidate(None);
    let conn = DB.lock().map_err(|_| FAILED)?;
    let tx = conn.unchecked_transaction().map_err(|_| FAILED)?;
    crate::database::dao::antigravity_control::change_tool_epoch(&tx).map_err(|_| FAILED)?;
    tx.commit().map_err(|_| FAILED)
}
