//! 仅调试桌面。持久记录证明本次配置归属，不足以恢复现场授权。
#![allow(dead_code)] // AP05 消费订阅及复核接口。
use super::{
    approval_bridge, config,
    peer::{ConfigRoot, Peer},
    transport::lock_launch_gate,
};
use crate::{
    database::{
        connection::DB,
        dao::{antigravity_control as ledger, settings},
    },
    monitor::{
        hook_listener::view,
        hooks::{self, approval as hook},
    },
    services::{antigravity_cli_setup as setup, antigravity_quota as quota},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::Duration,
};
use tokio::sync::watch;

mod sources;
type Result<T> = std::result::Result<T, &'static str>;
pub(crate) const KEY: &str = "antigravity.approval.v1";
const STALE: &str = "approval_stale";
const STORAGE: &str = "storage";
const UNAVAILABLE: &str = "approval_unavailable";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    revision: String,
    host: String,
    device_key: String,
    pairing: i64,
    tool_epoch: i64,
    owner: hook::Owner,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct State {
    build_allowed: bool,
    stage: &'static str,
    pub(crate) revision: Option<String>,
    device_id: Option<String>,
    file_name: Option<String>,
}

pub(crate) struct Grant {
    pub(crate) revision: String,
    pub(crate) device_id: String,
    pub(crate) device_key: String,
    pub(crate) host_id: String,
    pub(crate) file: PathBuf,
    pub(crate) workspace: PathBuf,
    pub(crate) helper: PathBuf,
    pub(crate) data_dir: PathBuf,
    pub(crate) after: u64,
    home: PathBuf,
    root: ConfigRoot,
    listener: PathBuf,
    setup: setup::SetupFacts,
    frozen: sources::Frozen,
    cli: quota::ProgramStamp,
    helper_stamp: quota::ProgramStamp,
    watched: Vec<(PathBuf, quota::ProgramStamp)>,
    record: Record,
    active: AtomicBool,
    confirmed: AtomicBool,
}

static LOCAL: Mutex<Option<Arc<Grant>>> = Mutex::new(None);
static NOTIFY: LazyLock<watch::Sender<Option<Arc<Grant>>>> =
    LazyLock::new(|| watch::channel(None).0);
pub(crate) fn subscribe() -> watch::Receiver<Option<Arc<Grant>>> {
    NOTIFY.subscribe()
}

fn local() -> Option<Arc<Grant>> {
    LOCAL.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
fn db<T>(f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let conn = DB.lock().map_err(|_| STORAGE)?;
    f(&conn)
}
fn saved(conn: &Connection) -> Result<Option<Record>> {
    settings::try_get_setting_conn(conn, KEY)
        .map_err(|_| STORAGE)?
        .map(|s| serde_json::from_str(&s).map_err(|_| STORAGE))
        .transpose()
}
fn pairing(conn: &Connection, device: &str, host: &str, now: i64) -> Result<i64> {
    if device.trim().is_empty()
        || host.is_empty()
        || settings::try_get_setting_conn(conn, "remote.host_id")
            .map_err(|_| STORAGE)?
            .as_deref()
            != Some(host)
        || !crate::database::dao::agent_tool::get_tool_enabled_checked_conn(conn, "antigravity")
            .map_err(|_| STORAGE)?
        || !matches!(setup::read_intent(conn), Ok(Some(true)) | Ok(None))
        || !crate::remote::pairing::device_valid_checked(conn, device, now).map_err(|_| STORAGE)?
    {
        return Err("device_unverified");
    }
    ledger::grant(conn, device).map_err(|_| "device_unverified")
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn birth_order() -> Result<u64> {
    #[cfg(target_os = "macos")]
    return u64::try_from(chrono::Utc::now().timestamp_micros()).map_err(|_| STALE);
    #[cfg(windows)]
    {
        let nanos = chrono::Utc::now().timestamp_nanos_opt().ok_or(STALE)?;
        u64::try_from(nanos / 100)
            .ok()
            .and_then(|t| t.checked_add(116_444_736_000_000_000))
            .ok_or(STALE)
    }
}

impl Grant {
    fn current(&self, conn: &Connection) -> bool {
        self.active.load(Ordering::Acquire)
            && self.setup.control_epoch == config::control_epoch()
            && setup::resolve_intent(setup::read_intent(conn), &self.setup)
                == setup::Intent::Enabled
            && ledger::tool_epoch(conn).ok() == Some(self.record.tool_epoch)
            && pairing(conn, &self.device_id, &self.host_id, now()) == Ok(self.record.pairing)
            && saved(conn).ok().flatten().as_ref() == Some(&self.record)
    }
    pub(crate) fn valid(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && self.confirmed.load(Ordering::Acquire)
            && self.setup.control_epoch == config::control_epoch()
    }
    pub(crate) fn authorized(&self, conn: &Connection) -> bool {
        self.valid() && self.current(conn)
    }

    // 周期检查只比较文件身份、元数据和设备代际；完整内容及签名查询限现场核验。
    fn watch_current(&self) -> Result<()> {
        db(|c| self.current(c).then_some(()).ok_or(STALE))?;
        if !self.root.is_current() {
            return Err(STALE);
        }
        sources::current(&self.home, &self.file, &self.frozen)?;
        for (path, stamp) in &self.watched {
            if quota::program_stamp(&sources::single(path)?)? != *stamp {
                return Err(STALE);
            }
        }
        Ok(())
    }

    fn files(&self) -> Result<()> {
        if !self.root.is_current()
            || sources::freeze(&self.home, &self.file)? != self.frozen
            || sources::helper()? != (self.helper.clone(), self.helper_stamp)
            || setup::collect_setup_facts(&self.home)? != self.setup
        {
            return Err(STALE);
        }
        hook::verify(
            &hooks::antigravity_hooks_config_path(&self.home),
            &self.listener,
            &self.record.owner,
        )
    }

    async fn recheck(self: &Arc<Self>) -> Result<()> {
        let grant = self.clone();
        blocking(move || grant.check()).await?;
        quota::approval_plugins(&self.root, &self.workspace, Some(self.cli)).await?;
        let grant = self.clone();
        blocking(move || grant.check()).await
    }
    fn check(&self) -> Result<()> {
        self.watch_current()?;
        self.files()?;
        db(|c| self.current(c).then_some(()).ok_or(STALE))
    }

    /// 旧服务和其他窗口只拒绝本次；授权、配置或外部来源失效则整代回收。
    pub(crate) async fn verify(self: &Arc<Self>, peer: &Peer) -> Result<()> {
        if !self.valid()
            || peer.cwd.as_os_str() != self.workspace.as_os_str()
            || peer.binding.config_identity.as_ref() != Some(&self.root)
            || peer.binding.installed != self.cli
            || peer.binding.mapped != self.cli
            || peer.binding.client_version != peer.binding.service_version
            || peer.facts.window.install_epoch != self.setup.install_epoch
            || peer.facts.window.config_revision.as_ref() != Some(&self.setup.revision)
        {
            return Err(STALE);
        }
        if peer.view.born <= self.after || peer.service.born <= self.after {
            return Err("approval_test_restart_required");
        }
        if let Err(reason) = self.recheck().await {
            invalidate(self);
            return Err(reason);
        }
        self.valid().then_some(()).ok_or(STALE)
    }

    fn state(&self) -> State {
        State {
            build_allowed: true,
            stage: if self.valid() { "confirmed" } else { "pending" },
            revision: Some(self.revision.clone()),
            device_id: Some(self.device_id.clone()),
            file_name: self
                .file
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_owned),
        }
    }
}

pub(crate) fn invalidate(grant: &Grant) {
    let _gate = lock_launch_gate();
    if grant.active.swap(false, Ordering::AcqRel) {
        NOTIFY.send_if_modified(|slot| {
            if slot.as_ref().is_some_and(|g| g.revision == grant.revision) {
                *slot = None;
                true
            } else {
                false
            }
        });
    }
}

pub(crate) fn read() -> Result<State> {
    let live = local();
    let (record, valid) =
        db(|conn| Ok((saved(conn)?, live.as_ref().is_some_and(|g| g.current(conn)))))?;
    if let Some(grant) = live {
        if valid {
            return Ok(grant.state());
        }
        invalidate(&grant);
    }
    Ok(State {
        build_allowed: true,
        stage: if record.is_some() { "inactive" } else { "off" },
        revision: record.map(|r| r.revision),
        device_id: None,
        file_name: None,
    })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| UNAVAILABLE)?
}

fn exclusive(home: &Path) -> Result<File> {
    sources::check_global(home)?;
    let path = home.join(".gemini/config/hooks.json.tuvis-approval.lock");
    let lock = view::open_regular(&path, true).map_err(|_| STALE)?;
    fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| STALE)?;
    Ok(lock)
}

struct Candidate {
    file: PathBuf,
    workspace: PathBuf,
    home: PathBuf,
    root: ConfigRoot,
    device: String,
    host: String,
    pairing: i64,
    tool_epoch: i64,
    frozen: sources::Frozen,
    setup: setup::SetupFacts,
    helper: PathBuf,
    helper_stamp: quota::ProgramStamp,
    listener: PathBuf,
}
impl Candidate {
    fn collect(device: String, file: PathBuf) -> Result<Self> {
        let home = dirs::home_dir().ok_or(UNAVAILABLE)?;
        let root = ConfigRoot::current().ok_or(UNAVAILABLE)?;
        let host = crate::commands::antigravity::current_host_id().map_err(|_| UNAVAILABLE)?;
        let setup = setup::collect_setup_facts(&home)?;
        if !setup.complete() || setup.install_epoch.is_none() {
            return Err(UNAVAILABLE);
        }
        let (pairing, tool_epoch) = db(|conn| {
            if saved(conn)?.is_some()
                || setup::resolve_intent(setup::read_intent(conn), &setup) != setup::Intent::Enabled
            {
                return Err(STALE);
            }
            Ok((
                pairing(conn, &device, &host, now())?,
                ledger::tool_epoch(conn).map_err(|_| STORAGE)?,
            ))
        })?;
        let listener = setup::installed_helper_for_home(&home);
        let frozen = sources::freeze(&home, &file)?;
        let workspace = file.parent().ok_or(UNAVAILABLE)?.to_owned();
        let (helper, helper_stamp) = sources::helper()?;
        Ok(Self {
            file,
            workspace,
            home,
            root,
            device,
            host,
            pairing,
            tool_epoch,
            frozen,
            setup,
            helper,
            helper_stamp,
            listener,
        })
    }
    fn install(self, cli: quota::ProgramStamp) -> Result<Arc<Grant>> {
        let _serial = setup::lock_setup_op();
        let _exclusive = exclusive(&self.home)?;
        if !self.root.is_current()
            || setup::collect_setup_facts(&self.home)? != self.setup
            || sources::freeze(&self.home, &self.file)? != self.frozen
            || sources::helper()? != (self.helper.clone(), self.helper_stamp)
            || db(|conn| {
                Ok(saved(conn)?.is_some()
                    || pairing(conn, &self.device, &self.host, now())? != self.pairing)
            })?
        {
            return Err(STALE);
        }
        let data_dir = self.home.join(".gemini/antigravity-cli");
        if !self.root.matches_dir(&data_dir) {
            return Err(STALE);
        }
        let path = hooks::antigravity_hooks_config_path(&self.home);
        let command = approval_bridge::helper_command(&self.helper).ok_or(UNAVAILABLE)?;
        let staged = hook::prepare(&path, &self.listener, &command)?;
        let owner = staged.owner.clone();
        let revision = format!("{:032x}", rand::random::<u128>());
        let device_key = ledger::device_key(&self.device);
        let record = Record {
            revision: revision.clone(),
            host: self.host.clone(),
            device_key: device_key.clone(),
            pairing: self.pairing,
            tool_epoch: self.tool_epoch,
            owner: owner.clone(),
        };
        // 仅登记恢复依据，进程内现场授权直到下方复核完成才存在。
        let raw = serde_json::to_string(&record).map_err(|_| STORAGE)?;
        {
            let _gate = lock_launch_gate();
            db(|conn| {
                let tx = conn.unchecked_transaction().map_err(|_| STORAGE)?;
                if !settings::try_insert_setting_conn(&tx, KEY, &raw).map_err(|_| STORAGE)?
                    || saved(&tx)?.as_ref() != Some(&record)
                    || ledger::tool_epoch(&tx).map_err(|_| STORAGE)? != record.tool_epoch
                    || pairing(&tx, &self.device, &self.host, now())? != record.pairing
                    || setup::resolve_intent(setup::read_intent(&tx), &self.setup)
                        != setup::Intent::Enabled
                    || self.setup.control_epoch != config::control_epoch()
                {
                    return Err(STALE);
                }
                tx.commit().map_err(|_| STORAGE)
            })?;
        }
        let commit = || -> Result<Arc<Grant>> {
            staged.publish(&path, &self.listener)?;
            let watched = [
                path.clone(),
                self.helper.clone(),
                self.listener.clone(),
                view::install_record_file(&self.home.join(".tuvis/events")),
                crate::monitor::antigravity::statusline::statusline_config_path(&self.home),
            ]
            .into_iter()
            .map(|path| {
                let stamp = quota::program_stamp(&sources::single(&path)?)?;
                Ok((path, stamp))
            })
            .collect::<Result<Vec<_>>>()?;
            let grant = Arc::new(Grant {
                revision,
                device_id: self.device,
                device_key,
                host_id: self.host,
                file: self.file,
                workspace: self.workspace,
                helper: self.helper,
                data_dir,
                after: birth_order()?,
                home: self.home,
                root: self.root,
                listener: self.listener,
                setup: self.setup,
                frozen: self.frozen,
                cli,
                helper_stamp: self.helper_stamp,
                record,
                watched,
                active: AtomicBool::new(true),
                confirmed: AtomicBool::new(false),
            });
            grant.files()?;
            let _gate = lock_launch_gate();
            db(|conn| grant.current(conn).then_some(()).ok_or(STALE))?;
            *LOCAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(grant.clone());
            Ok(grant)
        };
        let result = commit();
        if result.is_err() {
            // 先回滚，再删恢复依据。任一步失败都保留未授权记录供用户重试。
            hook::remove(&path, &owner)?;
            forget(&raw)?;
        }
        result
    }
}

pub(crate) async fn enable(device: String, file: PathBuf) -> Result<State> {
    let candidate = blocking(move || Candidate::collect(device, file)).await?;
    let cli = quota::approval_plugins(&candidate.root, &candidate.workspace, None).await?;
    let grant = blocking(move || candidate.install(cli)).await?;
    let state = grant.state();
    tokio::spawn(async move {
        while grant.active.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let g = grant.clone();
            if blocking(move || g.watch_current()).await.is_err() {
                invalidate(&grant);
                break;
            }
        }
    });
    Ok(state)
}

pub(crate) async fn confirm(revision: String) -> Result<State> {
    let g = local()
        .filter(|g| g.revision == revision && !g.valid())
        .ok_or(STALE)?;
    if let Err(reason) = g.recheck().await {
        invalidate(&g);
        return Err(reason);
    }
    blocking(move || publish(g)).await
}

fn publish(g: Arc<Grant>) -> Result<State> {
    let _gate = lock_launch_gate();
    db(|conn| g.current(conn).then_some(()).ok_or(STALE))?;
    if g.confirmed.swap(true, Ordering::AcqRel) {
        return Err(STALE);
    }
    NOTIFY.send_replace(Some(g.clone()));
    Ok(g.state())
}

pub(crate) fn clear(revision: &str) -> Result<State> {
    if let Some(g) = local().filter(|g| g.revision == revision) {
        invalidate(&g);
    }
    let _serial = setup::lock_setup_op();
    let home = dirs::home_dir().ok_or(UNAVAILABLE)?;
    let _exclusive = exclusive(&home)?;
    clear_locked(&home, revision)?;
    read()
}

fn clear_locked(home: &Path, revision: &str) -> Result<()> {
    let record = db(saved)?.filter(|r| r.revision == revision).ok_or(STALE)?;
    let raw = serde_json::to_string(&record).map_err(|_| STORAGE)?;
    hook::remove(&hooks::antigravity_hooks_config_path(home), &record.owner)?;
    forget(&raw)?;
    let mut slot = LOCAL.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|g| g.revision == revision) {
        *slot = None;
    }
    Ok(())
}

fn forget(raw: &str) -> Result<()> {
    let _gate = lock_launch_gate();
    db(|conn| {
        let count = conn
            .execute("DELETE FROM settings WHERE key=?1 AND value=?2", [KEY, raw])
            .map_err(|_| STORAGE)?;
        (count == 1).then_some(()).ok_or(STALE)
    })
}

/// 普通还原前收回所有审批权。锁留给调用方持有至普通还原结束，避免异进程在中途发布新配置。
pub(crate) struct RestoreApproval {
    home: PathBuf,
    _lock: Option<File>,
    hook_owner: Option<hook::Owner>,
    raw: Option<String>,
}

impl RestoreApproval {
    /// 绑定预检通过后才清理 Hook 文件与待清理记录；清理失败时记录仍可重试。
    pub(crate) fn cleanup_hook_file(&self) -> Result<()> {
        if let Some(owner) = &self.hook_owner {
            hook::remove(&hooks::antigravity_hooks_config_path(&self.home), owner)?;
        }
        if let Some(raw) = &self.raw {
            forget(raw)?;
        }
        Ok(())
    }
}

pub(crate) fn before_restore(home: &Path) -> Result<Option<RestoreApproval>> {
    if let Some(g) = local() {
        invalidate(&g);
    }
    if db(saved)?.is_none()
        && !home
            .join(".gemini/config")
            .try_exists()
            .map_err(|_| STALE)?
    {
        return Ok(None);
    }
    let lock = exclusive(home)?;
    let (raw, hook_owner) = if let Some(record) = db(saved)? {
        let raw = serde_json::to_string(&record).map_err(|_| STORAGE)?;
        let mut slot = LOCAL.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|g| g.revision == record.revision) {
            *slot = None;
        }
        (Some(raw), Some(record.owner))
    } else {
        (None, None)
    };
    Ok(Some(RestoreApproval {
        home: home.to_path_buf(),
        _lock: Some(lock),
        hook_owner,
        raw,
    }))
}

#[cfg(test)]
mod tests;
