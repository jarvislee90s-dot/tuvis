//! Antigravity CLI 原窗口接管：统一状态、一次性配置与恢复（R2 Task 10–13）。
//!
//! 只复用既有配置服务：共享服务 `antigravity_control::config`、信号通道安装
//! `commands::settings::install_antigravity_signal_channels_with_writer`、状态行
//! `monitor::antigravity::statusline`。不默认注册 `PreToolUse`，不覆盖用户自定义
//! 状态行，不重写无关配置，不关闭用户正在运行的 CLI。
use crate::commands::settings::{
    inspect_antigravity_signal_health, AntigravitySignalInstallReport,
};
use crate::services::antigravity_control::config::{self, SharedView};
use crate::services::antigravity_remote::CliDiagnosticStatus;
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CliSetupStatus {
    #[serde(flatten)]
    pub impact: crate::services::antigravity_remote::service_health::ServiceImpact,
    /// 共享服务档位：unset / off / attach / auto-start
    pub shared: String,
    pub shared_enabled: bool,
    /// 状态行：managed / missing / userCustom / invalidJson
    pub statusline: String,
    /// 监听器：present / missing / versionMismatch
    pub listener: String,
    /// 原窗口识别：verified / unverified / unselected
    pub window: String,
    /// 共享服务连接：connected / unconnected
    pub peer: String,
    /// 活动正文：readable / summary
    pub body: String,
    /// 普通消息发送：dev_test / unavailable
    pub send: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_reason: Option<String>,
    /// 共享配置是否由兔维斯保存（可恢复）
    pub owned: bool,
    pub supported: bool,
    /// 接管意愿（独立持久化键，不再直接由共享档位推导勾选）。
    pub takeover_enabled: bool,
    pub shared_mode: String,
    pub config_integrity: String,
    pub observer_state: String,
    pub action_pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diag_stage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_prompt: Option<String>,
    #[serde(default)]
    pub safe_stop_available: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CliSetupResult {
    pub shared: String,
    pub shared_outcome: String,
    pub shared_state: String,
    #[serde(flatten)]
    pub signals: AntigravitySignalInstallReport,
    pub statusline: String,
    pub listener: String,
    /// 状态行快照保存结果：saved / none / failed
    pub statusline_snapshot: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CliRestoreResult {
    pub shared: String,
    pub shared_outcome: String,
    pub hook_state: String,
    pub statusline_state: String,
    pub hook_removed: usize,
    pub statusline_removed: bool,
    /// 状态行恢复结果：removed / keptUserModified / noSnapshot / failed
    pub statusline_outcome: String,
}

fn observer_events_dir(home: &Path) -> std::path::PathBuf {
    home.join(".tuvis").join("events")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallCause<'a> {
    Upgrade,
    Configure,
    Repair { wrote: bool },
    Restore(&'a crate::monitor::hook_listener::install_record::InstallRecord),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallState {
    Owned,
    MigratedUnknownTime,
    Custom,
    Missing,
    Unverified,
}

type SetupError = &'static str;

fn managed_line(helper: &Path) -> serde_json::Value {
    crate::monitor::antigravity::statusline::managed_statusline(helper)
}

/// 身份核验由普通查询和写前核对共用，不在数据库临界区内读文件。
fn verified_source(
    home: &Path,
    helper: &Path,
) -> Result<(String, StatuslineSnapshot), InstallState> {
    use crate::monitor::{
        antigravity::statusline,
        hook_listener::{install_record, view},
    };
    use InstallState::*;
    let bundled = bundled_listener().ok_or(Unverified)?;
    let bin = home.join(".tuvis/bin");
    if helper != bin.join(bundled.file_name().ok_or(Unverified)?)
        || home != crate::database::connection::app_data_home()
    {
        return Err(Unverified);
    }
    let cfg = statusline::statusline_config_path(home);
    for dir in [
        home,
        &home.join(".tuvis"),
        &bin,
        &home.join(".gemini"),
        cfg.parent().ok_or(Unverified)?,
    ] {
        view::check_dir(dir, false).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Missing
            } else {
                Unverified
            }
        })?;
    }
    let desired = managed_line(helper);
    statusline::validate_statusline_command_for_platform(
        desired["command"].as_str().ok_or(Unverified)?,
        cfg!(windows),
    )
    .map_err(|_| Unverified)?;
    let snapshot = {
        let conn = crate::database::connection::DB
            .lock()
            .map_err(|_| Unverified)?;
        crate::database::dao::settings::try_get_setting_conn(&conn, &snapshot_key(helper))
            .map_err(|_| Unverified)?
    };
    let snapshot = snapshot
        .and_then(|s| serde_json::from_str::<StatuslineSnapshot>(&s).ok())
        .ok_or(Unverified)?;
    if snapshot.id.is_empty()
        || snapshot.helper != helper.to_string_lossy()
        || snapshot.written != desired
    {
        return Err(Unverified);
    }
    let helper_id = install_record::verified_helper(helper, &bundled).ok_or(Unverified)?;
    let _settings = statusline::SETTINGS_LOCK.lock().map_err(|_| Unverified)?;
    let bytes = view::read_limited(&cfg, 1024 * 1024).map_err(|_| Unverified)?;
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        .map_err(|_| Unverified)?;
    let doc = statusline::parse_config(text).map_err(|_| Unverified)?;
    match doc.get("statusLine") {
        Some(line) if statusline::managed_statusline_equivalent(line, &desired) => {
            Ok((helper_id, snapshot))
        }
        Some(_) => Err(Custom),
        None => Err(Missing),
    }
}

fn verified_install(
    home: &Path,
    helper: &Path,
) -> Option<crate::monitor::hook_listener::install_record::InstallRecord> {
    use crate::monitor::hook_listener::install_record;
    let events = observer_events_dir(home);
    let rec = install_record::load(&events)?;
    let (helper_id, snapshot) = verified_source(home, helper).ok()?;
    (rec.statusline_identity == install_record::statusline_identity(helper)
        && rec.helper_id == helper_id
        && rec.snapshot_id.as_deref() == Some(snapshot.id.as_str())
        && install_record::load(&events).as_ref() == Some(&rec))
    .then_some(rec)
}

pub(crate) fn reconcile_install(
    home: &Path,
    helper: &Path,
    cause: InstallCause<'_>,
) -> Result<InstallState, SetupError> {
    use crate::monitor::hook_listener::install_record;
    use InstallState::*;
    let _serial = lock_setup_op();
    let events = observer_events_dir(home);
    let identity = install_record::statusline_identity(helper);
    if let InstallCause::Restore(previous) = cause {
        if previous.statusline_identity != identity {
            return Ok(Unverified);
        }
        install_record::remove_if_same(&events, previous).map_err(|_| "install_unknown")?;
        return Ok(Missing);
    }
    let (helper_id, snapshot) = match verified_source(home, helper) {
        Ok(id) => id,
        Err(state) => return Ok(state),
    };
    let update = match cause {
        InstallCause::Configure => install_record::Update::Configure,
        InstallCause::Upgrade => install_record::Update::Migrate,
        InstallCause::Repair { wrote } => install_record::Update::Repair { wrote },
        InstallCause::Restore(_) => unreachable!(),
    };
    let binding = install_record::SnapshotBinding {
        id: &snapshot.id,
        legacy: !snapshot.requires_binding,
    };
    let rec = install_record::reconcile(&events, &helper_id, &identity, update, Some(binding))
        .map_err(|_| "install_unknown")?;
    if install_record::load(&events).as_ref() != Some(&rec) {
        return Err("install_unknown");
    }
    Ok(if rec.migrated_at_ms.is_some() {
        MigratedUnknownTime
    } else {
        Owned
    })
}

fn install_confirmed(home: &Path, helper: &Path, cause: InstallCause<'_>) -> bool {
    matches!(
        reconcile_install(home, helper, cause),
        Ok(InstallState::Owned | InstallState::MigratedUnknownTime)
    )
}

/// 仅主实例启动升级调用。已有用户无需重新开关接管，缺意愿键也不在这里补写。
pub(crate) fn startup_observer(home: &Path) {
    use crate::services::antigravity_control::trace::{Outcome, Trace};
    if crate::monitor::hook_listener::default_events_dir() != observer_events_dir(home)
        || crate::database::connection::app_data_home() != home
    {
        return;
    }
    let trace = Trace::current();
    let span = trace.begin("A1.02");
    let helper = crate::monitor::hooks::antigravity_hook_listener_path(home);
    match reconcile_install(home, &helper, InstallCause::Upgrade) {
        Ok(InstallState::Owned | InstallState::MigratedUnknownTime) => span.ok(),
        Ok(InstallState::Missing | InstallState::Custom) => {
            span.end(Outcome::Blocked, "config_absent")
        }
        _ => span.end(Outcome::Unknown, "install_unknown"),
    }
}

/// 阶段仅解释已观察到的调用。日志按桌面读取到的证据结算，缺证时不伪造 helper 侧事件。
pub(crate) fn observed_stage(dir: &Path, pid: u32, born: u64, root: &str) -> Option<String> {
    use crate::{
        monitor::hook_listener::view,
        services::antigravity_control::trace::{Outcome, Reference, Trace},
    };
    let trace = Trace::current().with_generation(Reference::new());
    let load = trace.begin("A1.02");
    let Some(rec) = dir.parent().and_then(Path::parent).and_then(|home| {
        let helper = crate::monitor::hooks::antigravity_hook_listener_path(home);
        verified_install(home, &helper)
    }) else {
        load.end(Outcome::Unknown, "install_unknown");
        trace.skip("A1.03", "install_unknown");
        trace.skip("A1.04", "install_unknown");
        return None;
    };
    load.ok();
    let call = trace.begin("A1.03");
    let Some(stage) = view::current_window_stage(dir, pid, born, root, &rec) else {
        call.end(Outcome::Unknown, "helper_missing");
        trace.skip("A1.04", "no_observation");
        return None;
    };
    call.ok();
    let publish = trace.begin("A1.04");
    if stage == "published" {
        publish.ok();
    } else {
        publish.end(Outcome::Blocked, "frame_invalid");
    }
    Some(stage)
}

/// 配置生效时间与真实观察结果推导窗口观察状态（纯逻辑；有效帧由调用方优先处理）。
#[cfg(any(
    test,
    all(
        feature = "agy-r6-harness",
        debug_assertions,
        any(target_os = "macos", windows)
    )
))]
pub(crate) fn observer_window_state(
    home: &Path,
    window_born_ms: Option<i64>,
    first_turn_completed: bool,
    config_complete: bool,
) -> crate::services::antigravity_remote::service_health::WindowObservation {
    use crate::services::antigravity_remote::service_health::WindowObservation as W;
    if !config_complete {
        return W::NoConfig;
    }
    let events = observer_events_dir(home);
    let Some(rec) = crate::monitor::hook_listener::install_record::load(&events) else {
        return W::Unknown;
    };
    classify_window(&rec, window_born_ms, first_turn_completed)
}

/// 缺帧时使用同一份已验证的安装记录，不能仅凭磁盘上还留着记录判断配置前后。
pub(crate) fn verified_window_state(
    home: &Path,
    born: Option<i64>,
) -> crate::services::antigravity_remote::service_health::WindowObservation {
    use crate::services::antigravity_remote::service_health::WindowObservation as W;
    let helper = crate::monitor::hooks::antigravity_hook_listener_path(home);
    verified_install(home, &helper).map_or(W::Unknown, |rec| classify_window(&rec, born, false))
}

fn classify_window(
    rec: &crate::monitor::hook_listener::install_record::InstallRecord,
    window_born_ms: Option<i64>,
    first_turn_completed: bool,
) -> crate::services::antigravity_remote::service_health::WindowObservation {
    use crate::services::antigravity_remote::service_health::WindowObservation as W;
    let Some(born) = window_born_ms.filter(|b| *b > 0) else {
        return W::Unknown;
    };
    if rec.migrated_at_ms.is_some_and(|at| born < at) {
        return W::Unknown;
    }
    if born < rec.installed_at_ms {
        return W::OldWindow;
    }
    if first_turn_completed {
        W::ObserverMissing
    } else {
        W::Connecting
    }
}

fn bundled_listener() -> Option<std::path::PathBuf> {
    let name = if cfg!(windows) {
        "tuvis-hook-listener.exe"
    } else {
        "tuvis-hook-listener"
    };
    let exe = std::env::current_exe().ok()?;
    let p = exe.parent()?.join(name);
    p.is_file().then_some(p)
}

/// 只读汇总状态。`diag` 为最近一次 CLI 连接诊断结果（None = 尚未检查）。
#[cfg(test)]
pub(crate) fn status_in(
    home: &Path,
    helper: &Path,
    bundled: Option<&Path>,
    diag: Option<CliDiagnosticStatus>,
) -> CliSetupStatus {
    let owned = config::access(None).map(|v| v.owned).unwrap_or(false);
    let mut s = status_full_in(home, helper, bundled, diag, None, owned, None, false);
    s.send = if diag == Some(CliDiagnosticStatus::Shared) && cfg!(any(target_os = "macos", windows))
    {
        "dev_test".into()
    } else {
        "unavailable".into()
    };
    s
}

pub(crate) const TAKEOVER_ENABLED_KEY: &str = "antigravity.takeover.enabled.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Intent {
    Enabled,
    Disabled,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    Storage,
    Invalid,
}

pub(crate) fn read_intent(conn: &rusqlite::Connection) -> Result<Option<bool>, ReadError> {
    crate::database::dao::settings::try_get_setting_conn(conn, TAKEOVER_ENABLED_KEY)
        .map_err(|_| ReadError::Storage)?
        .map(|raw| serde_json::from_str::<bool>(&raw).map_err(|_| ReadError::Invalid))
        .transpose()
}

#[cfg(test)]
pub(crate) fn read_takeover_enabled(conn: &rusqlite::Connection) -> Option<bool> {
    read_intent(conn).ok().flatten()
}

/// 文件和日志归属在数据库回调之外采集。程序内变更看控制代际，外部编辑看配置修订。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SetupFacts {
    pub(crate) owned: bool,
    pub(crate) shared: String,
    pub(crate) statusline: &'static str,
    pub(crate) listener: &'static str,
    pub(crate) revision: String,
    pub(crate) install_epoch: Option<u64>,
    pub(crate) control_epoch: u64,
}

impl SetupFacts {
    pub(crate) fn complete(&self) -> bool {
        crate::services::antigravity_remote::preflight_status(
            &self.shared,
            self.statusline,
            self.listener,
        )
        .is_ok()
    }
}

pub(crate) fn collect_setup_facts(home: &Path) -> Result<SetupFacts, &'static str> {
    use crate::services::antigravity_control::trace::{Outcome, Trace};
    let span = Trace::current().begin("A1.01");
    let result = span.context().scope(|| collect_setup_facts_inner(home));
    match &result {
        Ok(facts) if facts.statusline == "managed" => span.ok(),
        Ok(_) => span.end(Outcome::Blocked, "config_absent"),
        Err(_) => span.end(Outcome::Unknown, "config_error"),
    }
    result
}

fn collect_setup_facts_inner(home: &Path) -> Result<SetupFacts, SetupError> {
    // access 的归属日志归当前主机，不能混入另一根下的配置和 helper。
    if dirs::home_dir().as_deref() != Some(home) {
        return Err("home_changed");
    }
    let _setup = lock_setup_op_inner(Some(
        crate::services::antigravity_control::trace::Trace::current(),
    ));
    let control_epoch = config::control_epoch();
    let shared = config::access(None)?;
    let helper = installed_helper_for_home(home);
    let statusline = crate::monitor::antigravity::statusline::statusline_config_state_in_file(
        &crate::monitor::antigravity::statusline::statusline_config_path(home),
        &helper,
    )
    .as_str();
    let listener =
        crate::services::antigravity_remote::listener_state(&helper, bundled_listener().as_deref());
    let install_epoch = verified_install(home, &helper).map(|r| r.epoch);
    if control_epoch != config::control_epoch()
        || config::file_revision_in(home)? != shared.revision
    {
        return Err("config_stale");
    }
    Ok(SetupFacts {
        owned: shared.owned,
        shared: shared.mode,
        revision: shared.revision,
        listener,
        statusline,
        install_epoch,
        control_epoch,
    })
}

pub(crate) fn resolve_intent(raw: Result<Option<bool>, ReadError>, facts: &SetupFacts) -> Intent {
    match raw {
        Ok(Some(true)) => Intent::Enabled,
        Ok(Some(false)) => Intent::Disabled,
        Ok(None) if facts.owned && facts.complete() => Intent::Enabled,
        Ok(None) => Intent::Disabled,
        Err(_) => Intent::Unknown,
    }
}

pub(crate) fn write_takeover_enabled(
    conn: &rusqlite::Connection,
    enabled: bool,
) -> rusqlite::Result<()> {
    let raw = serde_json::to_string(&enabled).map_err(|_| rusqlite::Error::InvalidQuery)?;
    crate::database::dao::settings::try_set_setting_conn(conn, TAKEOVER_ENABLED_KEY, &raw)
}

/// 只有数据库连接时没有配置证据，缺键保守拒绝。
pub(crate) fn takeover_enabled_for_grant(conn: &rusqlite::Connection) -> bool {
    takeover_enabled_effective(conn, None)
}

/// 统一有效接管意愿：显式持久化键优先；缺键时按与桌面相同的配置判据派生（读取失败保守 false）。
pub(crate) fn takeover_enabled_effective(
    conn: &rusqlite::Connection,
    derived_when_absent: Option<bool>,
) -> bool {
    match read_intent(conn) {
        Ok(Some(enabled)) => enabled,
        Ok(None) => derived_when_absent.unwrap_or(false),
        Err(_) => false,
    }
}

/// 开发实测发送授权与接管意愿同时满足。
pub(crate) fn dev_grant_allowed_with_takeover(
    conn: &rusqlite::Connection,
    device_key: &str,
    host_id: &str,
    session_id: &str,
) -> bool {
    dev_authorized(conn, device_key, host_id, session_id) && takeover_enabled_for_grant(conn)
}

fn observer_state_from(
    diag: Option<CliDiagnosticStatus>,
    stage: Option<&str>,
    window_verified: bool,
) -> &'static str {
    use crate::services::antigravity_remote::CliDiagnosticStatus as D;
    if matches!(
        stage,
        Some(
            "origin_failed"
                | "parse_failed"
                | "publish_failed"
                | "statusline_fields_invalid"
                | "publish_lock_timeout"
        )
    ) {
        return "not_running";
    }
    if stage == Some("published") && window_verified {
        return "observed";
    }
    match diag {
        Some(
            D::Shared | D::SendChannelMissing | D::BodyUnreadable | D::PeerBusy | D::PeerUnverified,
        ) if window_verified => "observed",
        Some(
            D::FrameWaiting | D::FrameUnavailable | D::WindowBeforeConfig | D::ObserverNoRecord,
        )
        | None => "unobserved",
        Some(_) => "not_running",
    }
}

/// 纯内核统一状态来源（Task 02）：接管意愿、配置完整性、观察器、窗口/正文/发送/等待动作分别表达。
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(crate) fn status_full_in(
    home: &Path,
    helper: &Path,
    bundled: Option<&Path>,
    diag: Option<CliDiagnosticStatus>,
    diag_stage: Option<&str>,
    owned: bool,
    takeover_pref: Option<bool>,
    action_pending: bool,
) -> CliSetupStatus {
    let shared = config::read_mode_in(home).unwrap_or_else(|_| "unset".into());
    let signals = inspect_antigravity_signal_health(home, helper);
    let statusline = signals.statusline_state.to_string();
    let listener = crate::services::antigravity_remote::listener_state(helper, bundled).to_string();
    project_status(
        shared,
        statusline,
        listener,
        diag,
        diag_stage,
        owned,
        takeover_pref,
        action_pending,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn project_status(
    shared: String,
    statusline: String,
    listener: String,
    diag: Option<CliDiagnosticStatus>,
    diag_stage: Option<&str>,
    owned: bool,
    takeover_pref: Option<bool>,
    action_pending: bool,
) -> CliSetupStatus {
    use crate::services::antigravity_remote::CliDiagnosticStatus as D;
    let shared_enabled = matches!(shared.as_str(), "attach" | "auto-start");
    let config_integrity = if shared_enabled && statusline == "managed" && listener == "present" {
        "complete"
    } else {
        "incomplete"
    };
    let takeover_enabled =
        takeover_pref.unwrap_or_else(|| shared_enabled && config_integrity == "complete" && owned);
    let (window, peer, body) = match diag {
        None => ("unselected", "unconnected", "summary"),
        Some(D::Shared | D::SendChannelMissing | D::ContractUnknown | D::ContractIncompatible) => {
            ("verified", "connected", "readable")
        }
        Some(D::BodyUnreadable) => ("verified", "connected", "summary"),
        Some(D::PeerBusy | D::PeerUnverified | D::WindowNotConnected) => {
            ("verified", "unconnected", "summary")
        }
        Some(
            D::ServiceNotStarted
            | D::ServiceStarting
            | D::ServiceChanged
            | D::ServiceProgramStale
            | D::ServiceUntrusted
            | D::ServiceAuthTimeout
            | D::ServiceAuthRejected
            | D::ServiceUnreachable,
        ) => ("unverified", "unconnected", "summary"),
        Some(_) => ("unverified", "unconnected", "summary"),
    };
    let send_reason = match diag {
        Some(D::SendChannelMissing) => Some("send_channel_missing".into()),
        Some(D::ContractUnknown) => Some("contract_unknown".into()),
        Some(D::ContractIncompatible) => Some("contract_incompatible".into()),
        Some(D::Shared) if !cfg!(any(target_os = "macos", windows)) => {
            Some("send_channel_missing".into())
        }
        Some(D::Shared) => None,
        Some(D::BodyUnreadable) => Some("body_unreadable".into()),
        Some(D::SharedUnset) => Some("shared_unset".into()),
        Some(D::StatuslineMissing) => Some("statusline_missing".into()),
        Some(D::StatuslineUserCustom) => Some("statusline_user_custom".into()),
        Some(D::ListenerMissing) => Some("listener_missing".into()),
        Some(D::ListenerVersionMismatch) => Some("listener_version_mismatch".into()),
        Some(D::FrameWaiting) => Some("frame_waiting".into()),
        Some(D::ServiceNotStarted) => Some("service_not_started".into()),
        Some(D::ServiceStarting) => Some("service_starting".into()),
        Some(D::ServiceChanged) => Some("service_changed".into()),
        Some(D::ServiceProgramStale) => Some("service_program_stale".into()),
        Some(D::ServiceUntrusted) => Some("service_untrusted".into()),
        Some(D::ServiceAuthTimeout) => Some("service_auth_timeout".into()),
        Some(D::ServiceAuthRejected) => Some("service_auth_rejected".into()),
        Some(D::ServiceUnreachable) => Some("service_unreachable".into()),
        Some(D::WindowNotConnected) => Some("window_not_connected".into()),
        Some(D::WindowBeforeConfig) => Some("window_before_config".into()),
        Some(D::ObserverNoRecord) => Some("observer_no_record".into()),
        Some(_) => Some("window_unverified".into()),
        None => Some("not_checked".into()),
    };
    let send =
        if diag == Some(D::Shared) && cfg!(any(target_os = "macos", windows)) && takeover_enabled {
            "dev_test"
        } else {
            "unavailable"
        };
    let observer_state = observer_state_from(diag, diag_stage, window == "verified").to_string();
    CliSetupStatus {
        impact: Default::default(),
        shared: shared.clone(),
        shared_enabled,
        statusline,
        listener,
        window: window.into(),
        peer: peer.into(),
        body: body.into(),
        send: send.into(),
        send_reason,
        owned,
        supported: cfg!(any(target_os = "macos", windows)),
        takeover_enabled,
        shared_mode: shared,
        config_integrity: config_integrity.into(),
        observer_state,
        action_pending,
        diag_stage: diag_stage.map(str::to_owned),
        service_state: None,
        recovery_prompt: None,
        safe_stop_available: false,
    }
}

/// 统一桌面状态标签（与前端 `setupState` 同源语义）。
pub(crate) fn takeover_state_label(s: &CliSetupStatus) -> &'static str {
    if !s.takeover_enabled {
        return "disabled";
    }
    if s.config_integrity != "complete" {
        return "needsAction";
    }
    if s.window == "verified" && s.peer == "connected" && s.body == "readable" {
        return "ready";
    }
    if s.window == "unverified" && s.send_reason.as_deref() == Some("frame_waiting") {
        return "connecting";
    }
    "configured"
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CliRepairResult {
    pub cli_ok: bool,
    pub shared: String,
    pub shared_outcome: String,
    pub hook_state: String,
    pub statusline_state: String,
    pub listener: String,
    pub statusline_snapshot: String,
    pub config_integrity: String,
    pub repaired: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub installed_helper: String,
}

/// ACK 失败按本次安装时捕获的 before/written 回退。若外部已编辑，CAS 不写任何值。
fn save_or_restore(
    home: &Path,
    helper: &Path,
    changed: Option<(Option<serde_json::Value>, serde_json::Value)>,
    save: impl FnOnce(&Path, Option<serde_json::Value>, serde_json::Value) -> bool,
    write: impl FnOnce(&Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> String {
    use crate::monitor::antigravity::statusline;
    let Some((before, written)) = changed else {
        return "none".into();
    };
    if save(helper, before.clone(), written.clone()) {
        return "saved".into();
    }
    let cfg = statusline::statusline_config_path(home);
    let _ = statusline::restore_statusline_if_unchanged(&cfg, &written, before.as_ref(), write);
    "failed".into()
}

/// 仅显式修复允许补齐从未保存过的快照。已有冲突值和读取失败均不可覆盖。
fn recover_missing_snapshot(home: &Path, helper: &Path) -> Result<bool, SetupError> {
    use crate::monitor::antigravity::statusline;
    let key = snapshot_key(helper);
    let snapshot_exists = |conn: &rusqlite::Connection| -> Result<bool, SetupError> {
        crate::database::dao::settings::try_get_setting_conn(conn, &key)
            .map(|value| value.is_some())
            .map_err(|_| "storage")
    };
    {
        let conn = crate::database::connection::DB
            .lock()
            .map_err(|_| "storage")?;
        if snapshot_exists(&conn)? {
            return Ok(false);
        }
    }
    let desired = managed_line(helper);
    let path = statusline::statusline_config_path(home);
    let actual = statusline::read_managed_statusline_if_matches(&path, &desired, helper)
        .ok_or("config_stale")?;
    // 已知等效变体没有可信的安装前原值；显式修复不得伪造 before: None 快照。
    if actual != desired {
        return Err("config_stale");
    }
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| "storage")?;
    if snapshot_exists(&conn)? {
        return Ok(false);
    }
    let snapshot = StatuslineSnapshot {
        requires_binding: true,
        helper: helper.to_string_lossy().into_owned(),
        id: format!(
            "{}-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            rand::random::<u64>()
        ),
        before: None,
        written: desired,
    };
    let raw = serde_json::to_string(&snapshot).map_err(|_| "storage")?;
    conn.execute(
        "INSERT INTO settings(key,value) VALUES (?1,?2)",
        (&key, &raw),
    )
    .map_err(|_| "storage")?;
    Ok(true)
}

/// 文件事务仅报告配置文件及快照是否写入。最终修复还需下方入口核实安装代际。
#[allow(clippy::too_many_arguments)]
pub(crate) fn repair_in_with(
    home: &Path,
    helper: &Path,
    is_windows: bool,
    verify_cli: impl FnOnce() -> bool,
    enable_if_unset: bool,
    apply_shared: impl FnOnce(&str, &str) -> Result<SharedView, &'static str>,
    install_helper: impl FnOnce(&Path) -> std::path::PathBuf,
    write_statusline: impl FnOnce(&Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>
        + Copy,
    save_snapshot: impl FnOnce(&Path, Option<serde_json::Value>, serde_json::Value) -> bool,
) -> CliRepairResult {
    let _serial = lock_setup_op();
    let cli_ok = verify_cli();
    if !cli_ok {
        let current = config::read_mode_in(home).unwrap_or_else(|_| "unset".into());
        let signals = inspect_antigravity_signal_health(home, helper);
        let listener = crate::services::antigravity_remote::listener_state(
            helper,
            bundled_listener().as_deref(),
        )
        .to_string();
        return CliRepairResult {
            cli_ok: false,
            shared: current,
            shared_outcome: "cli_unverified".into(),
            hook_state: signals.hook_state.to_string(),
            statusline_state: signals.statusline_state.to_string(),
            listener,
            statusline_snapshot: "none".into(),
            config_integrity: "incomplete".into(),
            repaired: false,
            installed_helper: helper.to_string_lossy().into_owned(),
        };
    }

    let actual_helper = install_helper(helper);
    let (current_mode, cur_rev) =
        config::mode_and_revision_in(home).unwrap_or_else(|_| ("unset".into(), String::new()));
    let (mut shared_outcome, shared_state) =
        if matches!(current_mode.as_str(), "attach" | "auto-start") {
            ("preserved".to_string(), current_mode.clone())
        } else if enable_if_unset {
            match apply_shared(&cur_rev, "auto-start") {
                Ok(next) => ("enabled".to_string(), next.mode),
                Err(e) => (e.to_string(), current_mode.clone()),
            }
        } else {
            ("off".to_string(), current_mode.clone())
        };

    let after_shared_mode = config::read_mode_in(home).unwrap_or_else(|_| current_mode.clone());
    let shared_drifted = shared_outcome == "stale"
        || (!matches!(current_mode.as_str(), "attach" | "auto-start")
            && after_shared_mode != current_mode
            && after_shared_mode != "auto-start");

    let (signals, statusline_snapshot, hook_cas_failed) = if shared_drifted {
        (
            inspect_antigravity_signal_health(home, &actual_helper),
            "none".to_string(),
            false,
        )
    } else {
        let hooks_path = crate::monitor::hooks::antigravity_hooks_config_path(home);
        let hooks_before_res = read_hooks_doc_strict(&hooks_path);
        let hook_res = match &hooks_before_res {
            Ok(before) => crate::monitor::hooks::register_antigravity_hooks_in_file_cas(
                &hooks_path,
                crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS,
                &actual_helper,
                Some(before),
            ),
            Err(e) => Err(e.clone()),
        };
        let hook_cas_failed = matches!(&hook_res, Err(e) if e.contains("HOOKS_STALE"));

        let sl_cfg = crate::monitor::antigravity::statusline::statusline_config_path(home);
        let sl_snap =
            crate::monitor::antigravity::statusline::install_statusline_with_writer_snapshot(
                &sl_cfg,
                &actual_helper,
                is_windows,
                write_statusline,
            );
        let snap = save_or_restore(
            home,
            &actual_helper,
            sl_snap.ok().and_then(|s| s.changed),
            save_snapshot,
            write_statusline,
        );
        (
            inspect_antigravity_signal_health(home, &actual_helper),
            snap,
            hook_cas_failed,
        )
    };
    if hook_cas_failed && shared_outcome != "stale" {
        shared_outcome = "stale".into();
    }
    let bundled = bundled_listener();
    let listener =
        crate::services::antigravity_remote::listener_state(&actual_helper, bundled.as_deref())
            .to_string();
    let shared_now = config::read_mode_in(home).unwrap_or_else(|_| shared_state.clone());
    let shared_ok = matches!(shared_now.as_str(), "attach" | "auto-start");
    let complete = shared_ok
        && signals.statusline_state == "managed"
        && listener == "present"
        && !hook_cas_failed;
    let snapshot_ok = statusline_snapshot != "failed";
    CliRepairResult {
        cli_ok: true,
        shared: shared_now,
        shared_outcome,
        hook_state: signals.hook_state.to_string(),
        statusline_state: signals.statusline_state.to_string(),
        listener,
        statusline_snapshot,
        config_integrity: if complete {
            "complete".into()
        } else {
            "incomplete".into()
        },
        repaired: complete && signals.hook_state == "managed" && snapshot_ok && !hook_cas_failed,
        installed_helper: actual_helper.to_string_lossy().into_owned(),
    }
}

/// 生产修复：状态行、恢复快照、受信 helper 和持久记录全部一致后，才能提交意愿。
#[allow(clippy::too_many_arguments)]
pub(crate) fn repair_in_with_commit(
    home: &Path,
    helper: &Path,
    is_windows: bool,
    verify_cli: impl FnOnce() -> bool,
    enable_if_unset: bool,
    apply_shared: impl FnOnce(&str, &str) -> Result<SharedView, &'static str>,
    install_helper: impl FnOnce(&Path) -> std::path::PathBuf,
    write_statusline: impl FnOnce(&Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>
        + Copy,
    save_snapshot: impl FnOnce(&Path, Option<serde_json::Value>, serde_json::Value) -> bool,
    commit_intent: impl FnOnce(bool) -> Result<(), String>,
) -> (CliRepairResult, Option<String>) {
    let _serial = lock_setup_op();
    let mut res = repair_in_with(
        home,
        helper,
        is_windows,
        verify_cli,
        enable_if_unset,
        apply_shared,
        install_helper,
        write_statusline,
        save_snapshot,
    );
    if !res.repaired {
        return (res, None);
    }
    let actual = Path::new(&res.installed_helper);
    let wrote = res.statusline_snapshot == "saved";
    if !wrote {
        match recover_missing_snapshot(home, actual) {
            Ok(true) => res.statusline_snapshot = "saved".into(),
            Ok(false) => {}
            Err(_) => res.statusline_snapshot = "failed".into(),
        }
    }
    if res.statusline_snapshot == "failed"
        || !install_confirmed(home, actual, InstallCause::Repair { wrote })
    {
        res.config_integrity = "incomplete".into();
        res.repaired = false;
        return (res, None);
    }
    let err = commit_intent(true).err();
    if err.is_some() {
        res.repaired = false;
    }
    (res, err)
}

pub(crate) fn read_hooks_doc_strict(path: &std::path::Path) -> Result<serde_json::Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(serde_json::json!({})),
        Err(e) => return Err(format!("HOOKS_READ_FAIL: 读取 hooks.json 失败: {e}")),
    };
    if raw.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(trimmed)
        .map_err(|e| format!("HOOKS_PARSE_JSON: 解析 hooks.json 失败: {e}"))
}

/// 命令层关闭接管的单事务持久化：撤销开发实测授权并写入接管意愿 false（同一 DB 连接同一事务）。
pub(crate) fn disable_takeover_and_revoke_grant_tx(
    conn: &rusqlite::Connection,
) -> rusqlite::Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    clear_dev_grant(&tx)?;
    write_takeover_enabled(&tx, false)?;
    tx.commit()
}

/// 一键配置：启用 auto-start（仅当当前未启用且平台支持）、安装观察通道与托管状态行。
/// `apply_shared` 由调用方注入（生产为已验证 CLI 的 `config::access`）。
pub(crate) const STATUSLINE_SNAPSHOT_KEY: &str = "antigravity.statusline.snapshot.v1";

/// 快照键按 helper 隔离，避免不同主目录/并行测试互相认领同一共享单键。
pub(crate) fn snapshot_key(helper: &Path) -> String {
    format!("{}:{}", STATUSLINE_SNAPSHOT_KEY, helper.to_string_lossy())
}

/// 从已持久化的状态行快照中选出最近一次的实际 helper 路径（快照键按实际 helper 隔离，
/// 候选路径可能与其不同，不能只用候选路径反查）。
pub(crate) fn recorded_helper_from_snapshots(conn: &rusqlite::Connection) -> Option<String> {
    let pattern = format!("{}:%", STATUSLINE_SNAPSHOT_KEY);
    let mut stmt = conn
        .prepare("SELECT value FROM settings WHERE key LIKE ?1")
        .ok()?;
    let rows = stmt.query_map([pattern], |r| r.get::<_, String>(0)).ok()?;
    let mut best: Option<(String, String)> = None;
    for raw in rows.flatten() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(helper) = v.get("helper").and_then(|h| h.as_str()) else {
            continue;
        };
        if helper.is_empty() {
            continue;
        }
        let id = v
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or("")
            .to_string();
        if best.as_ref().map_or(true, |(b, _)| id > *b) {
            best = Some((id, helper.to_string()));
        }
    }
    best.map(|(_, h)| h)
}

/// 与配置写入/恢复/诊断共用的实际监听器路径解析（锁内调用方负责同步范围）。
pub(crate) fn installed_helper_for_home(home: &Path) -> std::path::PathBuf {
    let recorded = crate::database::connection::DB
        .lock()
        .ok()
        .and_then(|conn| recorded_helper_from_snapshots(&conn));
    crate::monitor::hooks::antigravity_hook_listener_path_for(home, recorded.as_deref())
}

// 串行化一键配置、修复与恢复的完整操作。同线程可重入，固定锁序：SETUP_OP_LOCK → LAUNCH_GATE → DB。
thread_local! {
    static SETUP_OP_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
static SETUP_OP_INNER: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) struct SetupOpGuard(
    Option<std::sync::MutexGuard<'static, ()>>,
    Option<crate::services::antigravity_control::trace::Trace>,
);
impl Drop for SetupOpGuard {
    fn drop(&mut self) {
        SETUP_OP_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        let release = self.1.map(|trace| trace.begin("S1.04"));
        drop(self.0.take());
        if let Some(release) = release {
            release.ok();
        }
    }
}
pub(crate) fn lock_setup_op() -> SetupOpGuard {
    lock_setup_op_inner(None)
}
fn lock_setup_op_inner(
    trace: Option<crate::services::antigravity_control::trace::Trace>,
) -> SetupOpGuard {
    let d = SETUP_OP_DEPTH.with(|cell| {
        let cur = cell.get();
        cell.set(cur + 1);
        cur
    });
    if d > 0 {
        SetupOpGuard(None, None)
    } else {
        let mut wait = trace.map(|trace| trace.begin("S1.03"));
        let guard = match SETUP_OP_INNER.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if let Some(wait) = &mut wait {
                    wait.monitor_lock();
                }
                SETUP_OP_INNER.lock().unwrap_or_else(|e| e.into_inner())
            }
        };
        if let Some(wait) = wait {
            wait.ok();
        }
        SetupOpGuard(Some(guard), trace)
    }
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct StatuslineSnapshot {
    helper: String,
    /// 每次快照独立代际，内容相同的新一代也能与旧快照区分。
    id: String,
    /// 写入安装记录失败时，新快照不能被识别成无需绑定的旧版快照。
    #[serde(default)]
    requires_binding: bool,
    before: Option<serde_json::Value>,
    written: serde_json::Value,
}

/// 只在实际写入时调用。修复同一受管值保留最初的恢复值，但必须换快照身份。
pub(crate) fn record_statusline_snapshot(
    helper: &Path,
    before: Option<serde_json::Value>,
    written: serde_json::Value,
) -> bool {
    use crate::database::dao::settings;
    let key = snapshot_key(helper);
    let Ok(conn) = crate::database::connection::DB.lock() else {
        return false;
    };
    let Ok(existing) = settings::try_get_setting_conn(&conn, &key) else {
        return false;
    };
    let helper = helper.to_string_lossy().into_owned();
    let before = existing
        .and_then(|s| serde_json::from_str::<StatuslineSnapshot>(&s).ok())
        .filter(|s| s.helper == helper && s.written == written)
        .map_or(before, |s| s.before);
    let snap = StatuslineSnapshot {
        helper,
        requires_binding: true,
        id: format!(
            "{}-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            rand::random::<u64>()
        ),
        before,
        written,
    };
    let Ok(raw) = serde_json::to_string(&snap) else {
        return false;
    };
    settings::try_set_setting_conn(&conn, &key, &raw).is_ok()
}

/// 恢复前校验快照归属与绑定；无记录或旧版无 snapshot_id 仅允许旧版未声明绑定的快照。
fn bound_statusline_snapshot<F: Fn(&str) -> Result<Option<String>, &'static str>>(
    helper: &Path,
    expected_snapshot_id: Option<&str>,
    read_snapshot: &F,
) -> Result<Option<(String, StatuslineSnapshot)>, ()> {
    let key = snapshot_key(helper);
    let raw = read_snapshot(&key).map_err(|_| ())?;
    let Some(raw) = raw else {
        return if expected_snapshot_id.is_some() {
            Err(())
        } else {
            Ok(None)
        };
    };
    let snapshot: StatuslineSnapshot = serde_json::from_str(&raw).map_err(|_| ())?;
    if snapshot.helper != helper.to_string_lossy()
        || snapshot.id.is_empty()
        || snapshot.written != managed_line(helper)
        || (snapshot.requires_binding && expected_snapshot_id.is_none())
        || expected_snapshot_id.is_some_and(|id| id != snapshot.id.as_str())
    {
        return Err(());
    }
    Ok(Some((raw, snapshot)))
}

fn restore_failed_result(home: &Path, helper: &Path) -> CliRestoreResult {
    let signals = inspect_antigravity_signal_health(home, helper);
    CliRestoreResult {
        shared: "unset".into(),
        shared_outcome: "unavailable".into(),
        hook_state: signals.hook_state.to_string(),
        statusline_state: signals.statusline_state.to_string(),
        hook_removed: 0,
        statusline_removed: false,
        statusline_outcome: "failed".into(),
    }
}

pub(crate) fn configure_in_with_intent(
    home: &Path,
    helper: &Path,
    is_windows: bool,
    apply_shared: impl FnOnce(&str, &str) -> Result<SharedView, &'static str>,
    commit_intent: impl FnOnce(bool) -> Result<(), String>,
) -> Result<CliSetupResult, String> {
    let _serial = lock_setup_op();
    let res = configure_in(home, helper, is_windows, apply_shared);
    // 只有共享服务已启用且托管状态行/快照确实持久化成功后才确认接管意愿开启。
    if (res.shared_outcome == "enabled" || res.shared_outcome == "alreadyEnabled")
        && res.statusline == "managed"
        && res.statusline_snapshot != "failed"
    {
        let cause = if res.statusline_snapshot == "saved" {
            InstallCause::Configure
        } else {
            InstallCause::Upgrade
        };
        if !install_confirmed(home, helper, cause) {
            return Err("install_unknown".into());
        }
        commit_intent(true)?;
    }
    Ok(res)
}

pub(crate) fn configure_in(
    home: &Path,
    helper: &Path,
    is_windows: bool,
    apply_shared: impl FnOnce(&str, &str) -> Result<SharedView, &'static str>,
) -> CliSetupResult {
    let _serial = lock_setup_op();
    let current = config::read_mode_in(home).unwrap_or_else(|_| "unset".into());
    let (shared_outcome, shared_state) = if matches!(current.as_str(), "attach" | "auto-start") {
        ("alreadyEnabled".to_string(), current)
    } else {
        match config::access(None) {
            Ok(view) if view.supported => match apply_shared(&view.revision, "auto-start") {
                Ok(next) => ("enabled".to_string(), next.mode),
                Err(e) => (e.to_string(), current),
            },
            Ok(_) => ("unsupported".to_string(), current),
            Err(_) => ("unavailable".to_string(), current),
        }
    };
    // 状态行快照由持锁安装器返回的确定性写入前后值保存，不在锁外回读认领用户后改。
    // 与恢复共用 SNAPSHOT_LOCK：安装+登记作为一个不可分割阶段。
    let (mut signals, changed) =
        crate::commands::settings::install_antigravity_signal_channels_with_snapshot(
            home,
            helper,
            is_windows,
            config::write_statusline,
        );
    let statusline_snapshot = save_or_restore(
        home,
        helper,
        changed,
        record_statusline_snapshot,
        config::write_statusline,
    );
    if statusline_snapshot == "failed" {
        signals.statusline_state = inspect_antigravity_signal_health(home, helper)
            .statusline_state
            .to_string();
        signals.statusline_outcome = "failed".into();
        signals.statusline_error = Some("snapshot_failed".into());
    }
    let bundled = bundled_listener();
    let listener =
        crate::services::antigravity_remote::listener_state(helper, bundled.as_deref()).to_string();
    let statusline = signals.statusline_state.clone();
    CliSetupResult {
        shared: shared_state.clone(),
        shared_outcome,
        shared_state,
        signals,
        statusline,
        listener,
        statusline_snapshot,
    }
}

/// 恢复原配置：仅当共享设置仍等于兔维斯写入的版本时恢复原值；信号通道只移除
/// 归属兔维斯且内容仍匹配的条目，用户后来做出的修改不会被覆盖。
#[cfg(test)]
pub(crate) fn restore_in(
    home: &Path,
    helper: &Path,
    restore_shared: impl FnOnce(&str) -> Result<SharedView, &'static str>,
) -> CliRestoreResult {
    restore_in_with(home, helper, || config::access(None), restore_shared)
}

/// 可注入共享配置读取的恢复内核（测试用隔离 home/连接，不读真实用户 home）。
#[cfg(test)]
pub(crate) fn restore_in_with(
    home: &Path,
    helper: &Path,
    read_shared: impl FnOnce() -> Result<SharedView, &'static str>,
    restore_shared: impl FnOnce(&str) -> Result<SharedView, &'static str>,
) -> CliRestoreResult {
    restore_in_with_store(
        home,
        helper,
        read_shared,
        restore_shared,
        |key| {
            let conn = crate::database::connection::DB
                .lock()
                .map_err(|_| "storage")?;
            crate::database::dao::settings::try_get_setting_conn(&conn, key).map_err(|_| "storage")
        },
        |key, raw| {
            if let Ok(conn) = crate::database::connection::DB.lock() {
                let _ = conn.execute("DELETE FROM settings WHERE key=?1 AND value=?2", (key, raw));
            }
        },
    )
}

/// 可注入共享配置读取与快照存储的恢复内核（测试用完全隔离存储，不触碰真实 home/DB）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn restore_in_with_full(
    home: &Path,
    helper: &Path,
    read_shared: impl FnOnce() -> Result<SharedView, &'static str>,
    restore_shared: impl FnOnce(&str) -> Result<SharedView, &'static str>,
    read_snapshot: impl Fn(&str) -> Result<Option<String>, &'static str>,
    delete_snapshot: impl Fn(&str, &str),
    after_preflight: impl FnOnce() -> Result<(), String>,
    clear_dev: impl FnOnce() -> Result<(), String>,
) -> Result<CliRestoreResult, String> {
    let _serial = lock_setup_op();
    let res = restore_in_with_store_inner(
        home,
        helper,
        read_shared,
        restore_shared,
        read_snapshot,
        delete_snapshot,
        after_preflight,
    )?;
    clear_dev()?;
    if res.statusline_removed && res.statusline_outcome == "failed" {
        return Err("install_unknown".into());
    }
    Ok(res)
}

#[cfg(test)]
pub(crate) fn restore_in_with_store(
    home: &Path,
    helper: &Path,
    read_shared: impl FnOnce() -> Result<SharedView, &'static str>,
    restore_shared: impl FnOnce(&str) -> Result<SharedView, &'static str>,
    read_snapshot: impl Fn(&str) -> Result<Option<String>, &'static str>,
    delete_snapshot: impl Fn(&str, &str),
) -> CliRestoreResult {
    restore_in_with_store_inner(
        home,
        helper,
        read_shared,
        restore_shared,
        read_snapshot,
        delete_snapshot,
        || Ok(()),
    )
    .unwrap_or_else(|_| restore_failed_result(home, helper))
}

#[allow(clippy::too_many_arguments)]
fn restore_in_with_store_inner(
    home: &Path,
    helper: &Path,
    read_shared: impl FnOnce() -> Result<SharedView, &'static str>,
    restore_shared: impl FnOnce(&str) -> Result<SharedView, &'static str>,
    read_snapshot: impl Fn(&str) -> Result<Option<String>, &'static str>,
    delete_snapshot: impl Fn(&str, &str),
    after_preflight: impl FnOnce() -> Result<(), String>,
) -> Result<CliRestoreResult, String> {
    let _serial = lock_setup_op();
    let previous =
        crate::monitor::hook_listener::install_record::previous(&observer_events_dir(home));
    if previous.is_err() {
        return Ok(restore_failed_result(home, helper));
    }
    let previous_record = previous.as_ref().ok().and_then(|record| record.as_ref());
    let expected_snapshot_id = previous_record.and_then(|record| record.snapshot_id.as_deref());
    let record_binding_ok = previous_record.is_none_or(|record| {
        record.statusline_identity
            == crate::monitor::hook_listener::install_record::statusline_identity(helper)
            && crate::monitor::hook_listener::install_record::file_fingerprint(helper).as_deref()
                == Some(record.helper_id.as_str())
    });
    let snapshot = if record_binding_ok {
        match bound_statusline_snapshot(helper, expected_snapshot_id, &read_snapshot) {
            Ok(snapshot) => snapshot,
            Err(()) => return Ok(restore_failed_result(home, helper)),
        }
    } else {
        return Ok(restore_failed_result(home, helper));
    };
    after_preflight()?;
    let (shared_outcome, shared_state) = match read_shared() {
        Ok(view) if view.owned || matches!(view.mode.as_str(), "attach" | "auto-start") => {
            match restore_shared(&view.revision) {
                Ok(next)
                    if next.revision == view.revision && !view.owned && next.mode == view.mode =>
                {
                    ("notOwned".to_string(), next.mode)
                }
                Ok(next) => ("restored".to_string(), next.mode),
                Err("stale") if !view.owned => ("notOwned".to_string(), view.mode),
                Err("stale") => ("stale".to_string(), view.mode),
                Err(e) => (e.to_string(), view.mode),
            }
        }
        Ok(view) => ("notOwned".to_string(), view.mode),
        Err(_) => ("unavailable".to_string(), "unset".into()),
    };
    // 状态行：使用预检取得的同一快照；写前仍由条件写核验当前配置。
    let (mut statusline_outcome, statusline_removed) = match snapshot {
        Some((raw, snapshot)) => {
            let key = snapshot_key(helper);
            let path = crate::monitor::antigravity::statusline::statusline_config_path(home);
            match crate::monitor::antigravity::statusline::restore_statusline_if_unchanged(
                &path,
                &snapshot.written,
                snapshot.before.as_ref(),
                config::write_statusline,
            ) {
                Ok(true) => {
                    // 仅删除本次读取到的那份快照；并发新配置保存的快照保留。
                    delete_snapshot(key.as_str(), raw.as_str());
                    ("removed", true)
                }
                Ok(false) => ("keptUserModified", false),
                Err(_) => ("failed", false),
            }
        }
        None => ("noSnapshot", false),
    };
    // Hook：只移除归属兔维斯且内容匹配的处理器，不触碰状态行。
    let hooks_cfg = crate::monitor::hooks::antigravity_hooks_config_path(home);
    let (hook_removed, hook_state) =
        match crate::monitor::hooks::unregister_antigravity_hooks_in_file(&hooks_cfg, helper) {
            Ok(n) => (
                n,
                inspect_antigravity_signal_health(home, helper)
                    .hook_state
                    .to_string(),
            ),
            Err(_) => (0, "failed".to_string()),
        };
    let signals = inspect_antigravity_signal_health(home, helper);
    if statusline_removed {
        match previous {
            Ok(Some(ref record))
                if matches!(
                    reconcile_install(home, helper, InstallCause::Restore(record)),
                    Ok(InstallState::Missing)
                ) => {}
            Ok(None) => {}
            _ => statusline_outcome = "failed",
        }
    }
    Ok(CliRestoreResult {
        shared: shared_state,
        shared_outcome,
        hook_state,
        statusline_state: signals.statusline_state.to_string(),
        hook_removed,
        statusline_removed,
        statusline_outcome: statusline_outcome.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::antigravity_remote::CliDiagnosticStatus as D;

    fn bind_snapshot_for_restore(home: &Path, helper: &Path) {
        use crate::monitor::hook_listener::install_record::{self, InstallRecord};
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        std::fs::write(helper, b"test-helper").unwrap();
        let key = snapshot_key(helper);
        let raw: String = crate::database::connection::DB
            .lock()
            .unwrap()
            .query_row("SELECT value FROM settings WHERE key=?1", [&key], |row| {
                row.get(0)
            })
            .unwrap();
        let snapshot: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let snapshot_id = snapshot["id"].as_str().unwrap().to_string();
        let record = InstallRecord {
            schema: 1,
            install_id: format!("test-install-{snapshot_id}"),
            epoch: 1,
            installed_at_ms: chrono::Utc::now().timestamp_millis(),
            migrated_at_ms: None,
            helper_id: install_record::file_fingerprint(helper).unwrap(),
            statusline_identity: install_record::statusline_identity(helper),
            snapshot_id: Some(snapshot_id),
        };
        install_record::save(&observer_events_dir(home), &record).unwrap();
    }

    #[test]
    fn agy_r2_setup_status_reports_first_failure() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        let s = status_in(home, &helper, None, Some(D::SharedUnset));
        assert_eq!(s.shared, "unset");
        assert!(!s.shared_enabled);
        assert_eq!(s.statusline, "missing");
        assert_eq!(s.listener, "missing");
        assert_eq!(s.window, "unverified");
        assert_eq!(s.send, "unavailable");
        assert_eq!(s.send_reason.as_deref(), Some("shared_unset"));
        let ok = status_in(home, &helper, None, Some(D::Shared));
        assert_eq!(ok.window, "verified");
        assert_eq!(ok.peer, "connected");
        assert_eq!(ok.body, "readable");
        #[cfg(target_os = "macos")]
        assert_eq!(ok.send, "dev_test");
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            // 未接入发送通道的平台：状态与诊断都如实拒绝。
            assert_eq!(ok.send, "unavailable");
            assert_eq!(ok.send_reason.as_deref(), Some("send_channel_missing"));
        }
        let body = status_in(home, &helper, None, Some(D::BodyUnreadable));
        assert_eq!(body.body, "summary");
        assert_eq!(body.window, "verified");
        assert_eq!(body.peer, "connected");
        assert_eq!(body.send_reason.as_deref(), Some("body_unreadable"));
        let pending = status_in(home, &helper, None, Some(D::FrameWaiting));
        assert_eq!(pending.window, "unverified");
        assert_eq!(pending.send_reason.as_deref(), Some("frame_waiting"));
        let no_channel = status_in(home, &helper, None, Some(D::SendChannelMissing));
        assert_eq!(no_channel.window, "verified");
        assert_eq!(no_channel.peer, "connected");
        assert_eq!(no_channel.send, "unavailable");
        assert_eq!(
            no_channel.send_reason.as_deref(),
            Some("send_channel_missing")
        );
    }

    #[test]
    fn agy_r2_configure_in_installs_channels_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        let first = configure_in(home, &helper, false, |_, _| Err("unavailable"));
        assert_eq!(first.signals.hook_outcome, "installed");
        assert_eq!(first.signals.statusline_outcome, "installed");
        assert_eq!(first.statusline, "managed");
        assert_eq!(first.listener, "missing");
        assert_eq!(first.statusline_snapshot, "saved");
        let second = configure_in(home, &helper, false, |_, _| Err("unavailable"));
        assert_eq!(second.signals.hook_outcome, "alreadyManaged");
        assert_eq!(second.signals.statusline_outcome, "alreadyManaged");
        assert_eq!(second.statusline_snapshot, "none");
        let hooks = std::fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap();
        assert!(!hooks.contains("PreToolUse"));
        let first_count = hooks.matches("tuvis-hook-listener").count();
        // 重复配置不重复添加 Hook。
        let _ = configure_in(home, &helper, false, |_, _| Err("unavailable"));
        let hooks_after = std::fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap();
        assert_eq!(
            hooks_after.matches("tuvis-hook-listener").count(),
            first_count
        );
    }

    #[test]
    fn agy_r2_configure_in_keeps_user_custom_statusline() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        let sl = home.join(".gemini/antigravity-cli/settings.json");
        std::fs::create_dir_all(sl.parent().unwrap()).unwrap();
        std::fs::write(
            &sl,
            r#"{"statusLine":{"command":"/usr/local/bin/my-statusline"},"other":7}"#,
        )
        .unwrap();
        let result = configure_in(home, &helper, false, |_, _| Err("unavailable"));
        assert_eq!(result.signals.statusline_outcome, "skippedUserCustom");
        assert_eq!(result.statusline, "userCustom");
        let after = std::fs::read_to_string(&sl).unwrap();
        assert!(after.contains("my-statusline"));
        assert!(after.contains("\"other\": 7") || after.contains("\"other\":7"));
    }

    #[test]
    fn agy_r2_restore_keeps_user_modified_statusline() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        if let Ok(conn) = crate::database::connection::DB.lock() {
            let _ = conn.execute("DELETE FROM settings WHERE key=?1", [snapshot_key(&helper)]);
        }
        configure_in(home, &helper, false, |_, _| Err("unavailable"));
        bind_snapshot_for_restore(home, &helper);
        // 用户后来把状态行改成自己的命令：恢复不得删除它。
        let sl = home.join(".gemini/antigravity-cli/settings.json");
        std::fs::write(
            &sl,
            r#"{"statusLine":{"command":"/usr/local/bin/my-statusline"}}"#,
        )
        .unwrap();
        let restored = restore_in(home, &helper, |_| Err("notOwned"));
        assert!(!restored.statusline_removed);
        assert_eq!(restored.statusline_outcome, "keptUserModified");
        let after = std::fs::read_to_string(&sl).unwrap();
        assert!(after.contains("my-statusline"));
    }

    #[test]
    fn agy_r2_restore_in_only_removes_owned_entries() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        if let Ok(conn) = crate::database::connection::DB.lock() {
            let _ = conn.execute("DELETE FROM settings WHERE key=?1", [snapshot_key(&helper)]);
        }
        configure_in(home, &helper, false, |_, _| Err("unavailable"));
        bind_snapshot_for_restore(home, &helper);
        // 用户后来在设置文件中加入自己的字段：恢复不得覆盖它。
        let sl = home.join(".gemini/antigravity-cli/settings.json");
        let mut doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&sl).unwrap()).unwrap();
        doc.as_object_mut()
            .unwrap()
            .insert("userKey".into(), serde_json::json!(1));
        std::fs::write(&sl, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        let restored = restore_in(home, &helper, |_| Err("notOwned"));
        assert_eq!(restored.shared_outcome, "notOwned");
        assert!(restored.statusline_removed);
        assert_eq!(restored.statusline_outcome, "removed");
        assert!(restored.hook_removed > 0);
        let after = std::fs::read_to_string(&sl).unwrap();
        assert!(after.contains("userKey"));
        assert!(!after.contains("tuvis-hook-listener"));
    }

    #[test]
    fn agy_r2_restore_without_snapshot_reports_no_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        if let Ok(conn) = crate::database::connection::DB.lock() {
            let _ = conn.execute("DELETE FROM settings WHERE key=?1", [snapshot_key(&helper)]);
        }
        let restored = restore_in(home, &helper, |_| Err("notOwned"));
        assert!(!restored.statusline_removed);
        assert_eq!(restored.statusline_outcome, "noSnapshot");
    }

    #[test]
    fn agy_r2_restore_requires_binding_snapshot_without_record_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        if let Ok(conn) = crate::database::connection::DB.lock() {
            let _ = conn.execute("DELETE FROM settings WHERE key=?1", [snapshot_key(&helper)]);
        }
        configure_in(home, &helper, false, |_, _| Err("unavailable"));
        let sl = home.join(".gemini/antigravity-cli/settings.json");
        let before = std::fs::read(&sl).unwrap();
        let restored = restore_in(home, &helper, |_| Err("notOwned"));
        assert!(!restored.statusline_removed);
        assert_eq!(restored.statusline_outcome, "failed");
        assert_eq!(std::fs::read(&sl).unwrap(), before);
    }

    #[test]
    fn agy_r2_restore_snapshot_read_error_fails_before_writes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        let hooks_path = crate::monitor::hooks::antigravity_hooks_config_path(home);
        let settings_path = crate::monitor::antigravity::statusline::statusline_config_path(home);
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        let hooks_before = br#"{"hooks":{"PreToolUse":[{"command":"keep"}]}}"#;
        let settings_before = br#"{"sharedServer":"attach","theme":"dark"}"#;
        std::fs::write(&hooks_path, hooks_before).unwrap();
        std::fs::write(&settings_path, settings_before).unwrap();
        let read_snapshot = |_: &str| -> Result<Option<String>, &'static str> { Err("storage") };
        let restored = restore_in_with_store(
            home,
            &helper,
            || panic!("must not read shared after snapshot read error"),
            |_| panic!("must not restore shared after snapshot read error"),
            read_snapshot,
            |_, _| panic!("must not delete snapshot after snapshot read error"),
        );
        assert_eq!(restored.statusline_outcome, "failed");
        assert!(!restored.statusline_removed);
        assert_eq!(restored.hook_removed, 0);
        assert_eq!(std::fs::read(&hooks_path).unwrap(), hooks_before);
        assert_eq!(std::fs::read(&settings_path).unwrap(), settings_before);
    }

    #[test]
    fn agy_r2_restore_bound_record_missing_snapshot_fails_before_writes() {
        use crate::monitor::hook_listener::install_record::{self, InstallRecord};
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        std::fs::write(&helper, b"test-helper").unwrap();
        let installed_at_ms = chrono::Utc::now().timestamp_millis();
        assert!(installed_at_ms > 0);
        let record = InstallRecord {
            schema: 1,
            install_id: "test-install-missing-snapshot".into(),
            epoch: 1,
            installed_at_ms,
            migrated_at_ms: None,
            helper_id: install_record::file_fingerprint(&helper).unwrap(),
            statusline_identity: install_record::statusline_identity(&helper),
            snapshot_id: Some("missing-snapshot".into()),
        };
        install_record::save(&observer_events_dir(home), &record).unwrap();
        let hooks_path = crate::monitor::hooks::antigravity_hooks_config_path(home);
        let settings_path = crate::monitor::antigravity::statusline::statusline_config_path(home);
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        let hooks_before = br#"{"hooks":{"PreToolUse":[{"command":"keep"}]}}"#;
        let settings_before = br#"{"sharedServer":"attach","theme":"dark"}"#;
        std::fs::write(&hooks_path, hooks_before).unwrap();
        std::fs::write(&settings_path, settings_before).unwrap();
        let read_snapshot = |_: &str| -> Result<Option<String>, &'static str> { Ok(None) };
        let restored = restore_in_with_store(
            home,
            &helper,
            || panic!("must not read shared when bound snapshot is missing"),
            |_| panic!("must not restore shared when bound snapshot is missing"),
            read_snapshot,
            |_, _| panic!("must not delete snapshot when bound snapshot is missing"),
        );
        assert_eq!(restored.statusline_outcome, "failed");
        assert!(!restored.statusline_removed);
        assert_eq!(restored.hook_removed, 0);
        assert_eq!(std::fs::read(&hooks_path).unwrap(), hooks_before);
        assert_eq!(std::fs::read(&settings_path).unwrap(), settings_before);
    }

    #[test]
    fn agy_r2_restore_rejects_snapshot_with_unknown_helper() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let helper = home.join(".tuvis/bin/tuvis-hook-listener");
        if let Ok(conn) = crate::database::connection::DB.lock() {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
                (snapshot_key(&helper), "{\"helper\":\"/other\"}"),
            );
        }
        let restored = restore_in(home, &helper, |_| Err("notOwned"));
        assert!(!restored.statusline_removed);
        assert_eq!(restored.statusline_outcome, "failed");
    }
}

/// 开发实测授权：桌面用户显式启用/撤销，仅作用于选定设备与原 CLI 会话。
/// 存于 settings 表，不通过 HTTP 参数开启，不依赖 #[cfg(test)] 模拟 Provider。
pub(crate) const DEV_TEST_KEY: &str = "antigravity.devtest.v1";

#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DevTestGrant {
    pub device_key: String,
    pub host_id: String,
    pub session_id: String,
    pub enabled: bool,
    pub updated_ms: i64,
    /// 显式主机范围（所有已配对设备）；缺省 false，旧版空设备记录不再静默匹配所有设备。
    #[serde(default)]
    pub host_wide: bool,
}

/// 只允许开发构建（debug）使用开发实测授权；正式发布构建不继承。
pub(crate) fn dev_test_build_allowed() -> bool {
    cfg!(debug_assertions)
}

pub(crate) fn read_dev_grant(conn: &rusqlite::Connection) -> Option<DevTestGrant> {
    let raw = crate::database::dao::settings::try_get_setting_conn(conn, DEV_TEST_KEY).ok()??;
    serde_json::from_str::<DevTestGrant>(&raw).ok()
}

pub(crate) fn write_dev_grant(
    conn: &rusqlite::Connection,
    grant: &DevTestGrant,
) -> rusqlite::Result<()> {
    let raw = serde_json::to_string(grant).map_err(|_| rusqlite::Error::InvalidQuery)?;
    crate::database::dao::settings::try_set_setting_conn(conn, DEV_TEST_KEY, &raw)
}

/// 清除开发实测授权（关闭 CLI 远程接管或显式撤销时）。
pub(crate) fn clear_dev_grant(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let grant = DevTestGrant {
        device_key: String::new(),
        host_id: String::new(),
        session_id: String::new(),
        enabled: false,
        updated_ms: chrono::Utc::now().timestamp_millis(),
        host_wide: false,
    };
    write_dev_grant(conn, &grant)
}

/// 当前动作是否获得开发实测授权：构建允许、已启用，且主机匹配。
/// 默认按已配对设备限定（可再按会话精确限定）；只有用户显式确认主机范围时
/// 设备/会话才为空（仍仅 debug 构建、仅当前已配对设备与已核实原窗口）。
pub(crate) fn dev_authorized(
    conn: &rusqlite::Connection,
    device_key: &str,
    host_id: &str,
    session_id: &str,
) -> bool {
    if !dev_test_build_allowed() {
        return false;
    }
    read_dev_grant(conn).is_some_and(|g| {
        g.enabled
            && g.host_id == host_id
            && if g.host_wide {
                true
            } else {
                !g.device_key.is_empty() && g.device_key == device_key
            }
            && (g.session_id.is_empty() || g.session_id == session_id)
    })
}

#[cfg(test)]
mod dev_tests {
    use super::*;

    fn conn() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .unwrap();
        c
    }

    #[test]
    fn agy_r3_clear_dev_grant_reports_storage_failure() {
        let c = conn();
        c.execute_batch(
            "CREATE TRIGGER block_dev BEFORE INSERT ON settings BEGIN SELECT RAISE(ABORT,'blocked'); END;",
        )
        .unwrap();
        assert!(clear_dev_grant(&c).is_err());
    }

    #[test]
    fn agy_r3_legacy_empty_device_grant_without_host_wide_is_rejected() {
        // 旧记录（无 host_wide 字段）按 false 解析：空设备不再匹配任何设备。
        let c = conn();
        let raw = r#"{"deviceKey":"","hostId":"h","sessionId":"","enabled":true,"updatedMs":1}"#;
        c.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
            (DEV_TEST_KEY, raw),
        )
        .unwrap();
        let parsed = read_dev_grant(&c).unwrap();
        assert!(!parsed.host_wide);
        if dev_test_build_allowed() {
            assert!(!dev_authorized(&c, "d", "h", "s"));
        }
    }

    #[test]
    fn agy_r3_host_wide_grant_requires_explicit_wildcard() {
        let c = conn();
        let device = DevTestGrant {
            device_key: "d".into(),
            host_id: "h".into(),
            session_id: String::new(),
            enabled: true,
            updated_ms: 1,
            host_wide: false,
        };
        write_dev_grant(&c, &device).unwrap();
        if dev_test_build_allowed() {
            assert!(dev_authorized(&c, "d", "h", "s1"));
            assert!(dev_authorized(&c, "d", "h", "s2"));
            assert!(!dev_authorized(&c, "other", "h", "s1"));
            // 显式主机范围（空设备/空会话）匹配所有已配对设备，但仍限当前主机。
            let host_wide = DevTestGrant {
                device_key: String::new(),
                session_id: String::new(),
                host_wide: true,
                ..device.clone()
            };
            write_dev_grant(&c, &host_wide).unwrap();
            assert!(dev_authorized(&c, "other", "h", "s1"));
            assert!(!dev_authorized(&c, "other", "other-host", "s1"));
            clear_dev_grant(&c).unwrap();
            assert!(!dev_authorized(&c, "d", "h", "s1"));
        } else {
            assert!(!dev_authorized(&c, "d", "h", "s1"));
        }
    }

    #[test]
    fn agy_r2_dev_grant_is_scoped_and_revocable() {
        let c = conn();
        assert!(!dev_authorized(&c, "d", "h", "s"));
        let grant = DevTestGrant {
            device_key: "d".into(),
            host_id: "h".into(),
            session_id: "s".into(),
            enabled: true,
            updated_ms: 1,
            host_wide: false,
        };
        write_dev_grant(&c, &grant).unwrap();
        if dev_test_build_allowed() {
            assert!(dev_authorized(&c, "d", "h", "s"));
            assert!(!dev_authorized(&c, "other", "h", "s"));
            assert!(!dev_authorized(&c, "d", "other", "s"));
            assert!(!dev_authorized(&c, "d", "h", "other"));
            let revoked = DevTestGrant {
                enabled: false,
                ..grant
            };
            write_dev_grant(&c, &revoked).unwrap();
            assert!(!dev_authorized(&c, "d", "h", "s"));
        } else {
            assert!(!dev_authorized(&c, "d", "h", "s"));
        }
    }
}

#[cfg(test)]
mod tests_r4;
