//! 跨进程配置生效记录（R5 Task 04）。
//!
//! 由桌面配置/修复命令写入，helper 进程与桌面进程共同读取；不依赖配置文件 mtime。
//! 本模块被 `tuvis-hook-listener` bin 以 `#[path]` 共享编译，只使用 std + serde。
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path, time::UNIX_EPOCH};

pub const SCHEMA: u32 = 1;
const MAX_RECORD_BYTES: u64 = 8192;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstallRecord {
    pub schema: u32,
    pub install_id: String,
    /// 跨进程配置代际（写入窗口阶段文件的 configEpoch 与桌面过滤共用此值）。
    pub epoch: u64,
    /// 观察器配置生效时间（Unix 毫秒），用于区分配置前旧窗与配置后新窗。
    pub installed_at_ms: i64,
    /// 旧安装迁移时仅有核验时间，installed_at_ms 为 0。原 R5 记录不含此字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrated_at_ms: Option<i64>,
    /// helper 二进制指纹（FNV-1a + 长度）；监听器升级会改变该值。
    pub helper_id: String,
    /// 受管状态行身份（helper 路径派生）；用户改其他配置字段不影响该值。
    pub statusline_identity: String,
    /// 每次实际重写状态行都会生成新快照。R5 的旧记录在受控迁移时补齐。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 文件身份只用于识别代际，受信依据是同一次读取与随包副本逐字节一致。
fn fingerprint(bytes: &[u8]) -> String {
    format!("{:016x}-{}", fnv(bytes), bytes.len())
}

const MAX_HELPER_BYTES: u64 = 128 * 1024 * 1024;

pub fn file_fingerprint(path: &Path) -> Option<String> {
    super::view::read_limited(path, MAX_HELPER_BYTES)
        .ok()
        .map(|b| fingerprint(&b))
}

pub(crate) fn verified_helper(helper: &Path, bundled: &Path) -> Option<String> {
    let file = super::view::open_regular(helper, false).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata().ok()?.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    let bytes = super::view::read_handle(file, MAX_HELPER_BYTES).ok()?;
    let expected = super::view::read_limited(bundled, MAX_HELPER_BYTES).ok()?;
    (!bytes.is_empty() && bytes == expected).then(|| fingerprint(&bytes))
}

pub fn statusline_identity(helper: &Path) -> String {
    let raw = helper.to_string_lossy();
    format!("managed:{:016x}", fnv(raw.as_bytes()))
}

fn record_path(events_dir: &Path) -> std::path::PathBuf {
    super::view::install_record_file(events_dir)
}

fn load_checked(events_dir: &Path) -> io::Result<InstallRecord> {
    super::view::check_observer_dir(events_dir, false)?;
    let raw = super::view::read_limited(&record_path(events_dir), MAX_RECORD_BYTES)?;
    let rec: InstallRecord =
        serde_json::from_slice(&raw).map_err(|_| io::ErrorKind::InvalidData)?;
    if rec.schema != SCHEMA
        || rec.epoch == 0
        || rec.install_id.is_empty()
        || rec.helper_id.is_empty()
        || rec.statusline_identity.is_empty()
        || !matches!(
            (rec.installed_at_ms, rec.migrated_at_ms),
            (1.., None) | (0, Some(1..))
        )
        || rec.observed_at_ms() > super::now_unix().saturating_add(1).saturating_mul(1000)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(rec)
}

impl InstallRecord {
    pub(crate) fn observed_at_ms(&self) -> i64 {
        self.migrated_at_ms.unwrap_or(self.installed_at_ms)
    }
}

pub fn load(events_dir: &Path) -> Option<InstallRecord> {
    load_checked(events_dir).ok()
}

fn lock(events_dir: &Path) -> io::Result<fs::File> {
    super::view::check_observer_dir(events_dir, true)?;
    super::view::lock_file_for(&record_path(events_dir))
}

fn write_locked(events_dir: &Path, rec: &InstallRecord) -> io::Result<()> {
    let raw = serde_json::to_vec(rec).map_err(io::Error::other)?;
    if raw.len() as u64 > MAX_RECORD_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    super::view::atomic_write(&record_path(events_dir), &raw)
}

pub fn save(events_dir: &Path, rec: &InstallRecord) -> io::Result<()> {
    let _guard = lock(events_dir)?;
    write_locked(events_dir, rec)
}

pub fn remove(events_dir: &Path) {
    if let Ok(_guard) = lock(events_dir) {
        let _ = fs::remove_file(record_path(events_dir));
    }
}

pub(crate) fn previous(events_dir: &Path) -> io::Result<Option<InstallRecord>> {
    match load_checked(events_dir) {
        Ok(record) => Ok(Some(record)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 只撤销恢复开始时捕获的那一代，保留其它进程已经完成的新安装。
pub(crate) fn remove_if_same(events_dir: &Path, expected: &InstallRecord) -> io::Result<()> {
    let _guard = lock(events_dir)?;
    if previous(events_dir)?.as_ref() == Some(expected) {
        fs::remove_file(record_path(events_dir))?;
    }
    Ok(())
}

pub fn current_epoch(events_dir: &Path) -> Option<u64> {
    load(events_dir).map(|r| r.epoch)
}

pub fn ensure(events_dir: &Path, helper: &Path, statusline_id: &str) -> Option<InstallRecord> {
    let helper_id = file_fingerprint(helper)?;
    reconcile(events_dir, &helper_id, statusline_id, Update::Ensure, None).ok()
}

pub(crate) struct SnapshotBinding<'a> {
    pub id: &'a str,
    pub legacy: bool,
}

pub(crate) enum Update {
    Ensure,
    Migrate,
    Configure,
    Repair { wrote: bool },
}

/// 一次持锁完成读、判代和替换。旧快照首次补记只知道观察时间，不推断安装时间。
pub(crate) fn reconcile(
    events_dir: &Path,
    helper_id: &str,
    statusline_id: &str,
    update: Update,
    binding: Option<SnapshotBinding<'_>>,
) -> io::Result<InstallRecord> {
    let _guard = lock(events_dir)?;
    let wrote_line = matches!(update, Update::Configure | Update::Repair { wrote: true });
    let installed_now = wrote_line || matches!(update, Update::Ensure);
    let repair = matches!(update, Update::Repair { .. });
    match load_checked(events_dir) {
        Ok(mut prev)
            if !wrote_line
                && prev.helper_id == helper_id
                && prev.statusline_identity == statusline_id =>
        {
            match &binding {
                None => return Ok(prev),
                Some(b) if prev.snapshot_id.as_deref() == Some(b.id) => return Ok(prev),
                // 只允许同一套旧版证据补绑定。新版快照已换代时即使路径和字节相同也不能复活旧帧。
                Some(b)
                    if prev.snapshot_id.is_none()
                        && b.legacy
                        && matches!(update, Update::Migrate) =>
                {
                    prev.snapshot_id = Some(b.id.to_owned());
                    write_locked(events_dir, &prev)?;
                    return Ok(prev);
                }
                _ => {}
            }
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) if repair && e.kind() == io::ErrorKind::InvalidData => {
            // 只替换普通、受限且内容损坏的记录，链接、目录及超限仍拒绝。
            super::view::read_limited(&record_path(events_dir), MAX_RECORD_BYTES)?;
        }
        Err(e) => return Err(e),
    }
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let observed = i64::try_from(now.as_millis()).map_err(io::Error::other)?;
    let seed = format!(
        "{}:{}:{}:{}",
        now.as_nanos(),
        std::process::id(),
        helper_id,
        statusline_id
    );
    let epoch = fnv(seed.as_bytes()) | 1;
    let rec = InstallRecord {
        schema: SCHEMA,
        install_id: format!("{epoch:016x}-{observed}"),
        epoch,
        installed_at_ms: if installed_now { observed } else { 0 },
        migrated_at_ms: (!installed_now).then_some(observed),
        helper_id: helper_id.to_owned(),
        statusline_identity: statusline_id.to_owned(),
        snapshot_id: binding.map(|b| b.id.to_owned()),
    };
    write_locked(events_dir, &rec)?;
    Ok(rec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_r5_t04_record_roundtrip_and_stability() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".tuvis").join("events");
        let helper = dir.path().join("helper");
        fs::write(&helper, b"helper-v1").unwrap();
        let id = statusline_identity(&helper);
        let first = ensure(&events, &helper, &id).unwrap();
        // 同一 helper/状态行身份：再次 ensure 不推进生效记录（修复/重启不误判旧窗）。
        let again = ensure(&events, &helper, &id).unwrap();
        assert_eq!(first, again);
        assert_eq!(load(&events).unwrap(), first);
        // 监听器升级（helper 内容变化）→ 新代际。
        fs::write(&helper, b"helper-v2").unwrap();
        let upgraded = ensure(&events, &helper, &id).unwrap();
        assert_ne!(upgraded.epoch, first.epoch);
        assert_ne!(upgraded.helper_id, first.helper_id);
        assert_ne!(upgraded.install_id, first.install_id);
        // 记录文件超限/非文件不受理。
        let path = record_path(&events);
        fs::write(&path, vec![b'x'; 16384]).unwrap();
        assert!(load(&events).is_none());
        fs::remove_file(&path).unwrap();
        fs::create_dir_all(&path).unwrap();
        assert!(load(&events).is_none());
    }
}
