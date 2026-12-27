//! 桌面绑定官方实例入口。只持久化 PID、启动秒和实例 ID，不推断账号或会话归属。
use crate::{
    adapter::{antigravity::find_antigravity_processes, scan_bus},
    session::{AgentType, ProcessForm},
};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use std::{collections::BTreeSet, time::Duration};

const PREFIX: &str = "https://antigravity.google.com/r/";
const CHOOSER: &str = "https://accounts.google.com/AccountChooser?";
const DB_ERROR: &str = "storage";
type Key = (u32, u64);

// R5 Task 01：共享服务健康观察的测试契约边界（R4 基线 RED；Task 02 实现分类）。
pub(crate) mod service_health;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Instance {
    pid: u32,
    generation: u64,
    live: bool,
    official_url: Option<String>,
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn safe_raw(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 4096
        && s.bytes()
            .all(|c| c.is_ascii_graphic() && !matches!(c, b'\\' | b'#'))
        && s.as_bytes().iter().enumerate().all(|(i, b)| {
            *b != b'%'
                || s.as_bytes()
                    .get(i + 1..i + 3)
                    .is_some_and(|v| v.iter().all(u8::is_ascii_hexdigit))
        })
}

fn direct_id(raw: &str) -> Option<String> {
    if !safe_raw(raw) {
        return None;
    }
    let rest = raw.strip_prefix(PREFIX)?;
    let id = rest.split_once('?').map_or(rest, |(id, _)| id);
    if !valid_id(id) {
        return None;
    }
    let parsed = reqwest::Url::parse(raw).ok()?;
    for (key, value) in parsed.query_pairs() {
        if value.contains(['\\', '\r', '\n', '\0'])
            || value.contains("://")
            || value.starts_with("//")
        {
            return None;
        }
        match key.as_ref() {
            "p" if value.strip_prefix("c/").is_some_and(valid_id) => {}
            "authuser" | "email" | "login_hint" | "account" | "token" | "access_token"
            | "id_token" | "code" | "state" | "key" | "session" | "hl" => {}
            _ => return None,
        }
    }
    Some(id.to_owned())
}

// 不先用 URL 解析器归一化路径，避免点段、默认端口、反斜线等被消去。
fn instance_id(raw: &str) -> Option<String> {
    if !safe_raw(raw) {
        return None;
    }
    if !raw.starts_with(CHOOSER) {
        return direct_id(raw);
    }
    let mut target = None;
    let parsed = reqwest::Url::parse(raw).ok()?;
    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "continue" if target.is_none() => target = Some(direct_id(&value)?),
            "Email" | "email" | "authuser" | "hl" | "login_hint" | "service"
                if !value.contains("://") && !value.contains('\\') => {}
            _ => return None,
        }
    }
    target
}

pub(crate) fn live_app(pid: u32, generation: u64) -> bool {
    if pid == 0 || generation == 0 {
        return false;
    }
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
        true,
        sysinfo::ProcessRefreshKind::nothing()
            .with_exe(sysinfo::UpdateKind::Always)
            .with_cmd(sysinfo::UpdateKind::Always),
    );
    find_antigravity_processes(&system).iter().any(|p| {
        p.pid == pid
            && p.start_time == generation
            && p.form == ProcessForm::App
            && p.exe
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .is_some_and(|s| {
                    matches!(
                        s.to_ascii_lowercase().as_str(),
                        "antigravity" | "antigravity.exe" | "antigravity-desktop"
                    )
                })
    })
}

fn app_key(id: &str, pid: u32) -> Option<Key> {
    let (form, start, expected, _) = crate::monitor::antigravity::parse_session_id(id)?;
    (pid == expected && form == ProcessForm::App).then_some((pid, start))
}

fn board() -> BTreeSet<Key> {
    let age = Duration::from_secs(2);
    let snap = scan_bus::ensure_fresh(age, Duration::from_secs(3));
    if snap.degraded || snap.scanned_at.elapsed() > age {
        return BTreeSet::new();
    }
    snap.data
        .sessions
        .iter()
        .filter(|s| s.agent_type == AgentType::Antigravity && s.form == ProcessForm::App)
        .filter_map(|s| app_key(&s.id, s.pid))
        .collect()
}

/// 读取当前 Tuvis 主机持久保存的官方网页入口（不绑定 PID/代际）。
pub(crate) fn saved_official_url(conn: &Connection) -> Option<String> {
    if !conn.table_exists(None, "antigravity_remote").ok()? {
        return None;
    }
    let id: String = conn
        .query_row(
            "SELECT instance_id FROM antigravity_remote WHERE slot=1",
            [],
            |r| r.get(0),
        )
        .optional()
        .ok()??;
    valid_id(&id).then(|| format!("{PREFIX}{id}"))
}

/// 兼容旧调用签名：官方地址是当前主机的网页入口，不再按 PID/代际过滤。
pub(crate) fn official_url(conn: &Connection, _pid: u32, _generation: u64) -> Option<String> {
    saved_official_url(conn)
}

fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS antigravity_remote(slot INTEGER PRIMARY KEY CHECK(slot=1), pid INTEGER NOT NULL, generation INTEGER NOT NULL, instance_id TEXT NOT NULL)")
}

fn persist(conn: &Connection, key: Key, id: Option<&str>) -> rusqlite::Result<()> {
    init(conn)?;
    if let Some(id) = id {
        let generation = i64::try_from(key.1).map_err(|_| rusqlite::Error::InvalidQuery)?;
        // PID 与代际仅作诊断记录，不参与网页入口的可用性判断。
        conn.execute("INSERT OR REPLACE INTO antigravity_remote(slot,pid,generation,instance_id) VALUES(1,?1,?2,?3)",(key.0,generation,id))?;
    } else {
        conn.execute("DELETE FROM antigravity_remote WHERE slot=1", [])?;
    }
    Ok(())
}

fn saved(conn: &Connection) -> rusqlite::Result<BTreeSet<Key>> {
    if !conn.table_exists(None, "antigravity_remote")? {
        return Ok(BTreeSet::new());
    }
    let mut stmt = conn.prepare("SELECT pid,generation FROM antigravity_remote WHERE slot=1")?;
    let rows = stmt.query_map([], |r| {
        let generation = r.get::<_, i64>(1)?;
        Ok((
            r.get(0)?,
            u64::try_from(generation)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(1, generation))?,
        ))
    })?;
    rows.collect()
}

// 返回已保存的 (诊断 PID/代际, 实例 ID)；旧库单槽行同样适用。
fn saved_rows(conn: &Connection) -> rusqlite::Result<Vec<(Key, String)>> {
    if !conn.table_exists(None, "antigravity_remote")? {
        return Ok(Vec::new());
    }
    let mut stmt =
        conn.prepare("SELECT pid,generation,instance_id FROM antigravity_remote WHERE slot=1")?;
    let rows = stmt.query_map([], |r| {
        let generation = r.get::<_, i64>(1)?;
        Ok((
            (
                r.get(0)?,
                u64::try_from(generation)
                    .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(1, generation))?,
            ),
            r.get::<_, String>(2)?,
        ))
    })?;
    rows.collect()
}

pub fn list() -> Result<Vec<Instance>, &'static str> {
    let active: BTreeSet<_> = board()
        .into_iter()
        .filter(|&(pid, generation)| live_app(pid, generation))
        .collect();
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| DB_ERROR)?;
    let saved = saved_rows(&conn).map_err(|_| DB_ERROR)?;
    let saved_url = saved_official_url(&conn);
    let mut out: Vec<Instance> = active
        .iter()
        .map(|&(pid, generation)| Instance {
            pid,
            generation,
            live: true,
            official_url: saved
                .iter()
                .any(|((p, g), _)| (*p, *g) == (pid, generation))
                .then_some(saved_url.clone())
                .flatten(),
        })
        .collect();
    // 未与活跃实例重合的已保存入口以 live=false 呈现，仅作诊断，不再阻断管理。
    for ((pid, generation), _) in saved {
        if !active.contains(&(pid, generation)) {
            out.push(Instance {
                pid,
                generation,
                live: false,
                official_url: saved_url.clone(),
            });
        }
    }
    Ok(out)
}

pub fn change(pid: u32, generation: u64, url: Option<String>) -> Result<(), &'static str> {
    // 桌面可在 App 未运行时管理已保存入口；只校验官方地址格式并剥离无关参数。
    let id = if let Some(raw) = url {
        Some(instance_id(&raw).ok_or("invalid")?)
    } else {
        None
    };
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| DB_ERROR)?;
    persist(&conn, (pid, generation), id.as_deref()).map_err(|_| DB_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_target_strips_hints_and_rejects_redirects() {
        assert_eq!(instance_id("https://antigravity.google.com/r/test-A_1?p=c%2Fchat&authuser=test%40example.org&token=secret").as_deref(),Some("test-A_1"));
        assert_eq!(instance_id("https://accounts.google.com/AccountChooser?Email=test%40example.org&continue=https%3A%2F%2Fantigravity.google.com%2Fr%2Ftest-A_1%3Fp%3Dc%252Fchat").as_deref(),Some("test-A_1"));
        for bad in [
            "http://antigravity.google.com/r/test",
            "https://antigravity.google.com:443/r/test",
            "https://antigravity.google.com.evil.invalid/r/test",
            "https://a@antigravity.google.com/r/test",
            "https://antigravity.google.com/r/../r/test",
            "https://antigravity.google.com/r/%2e%2e",
            "https://antigravity.google.com/r/test#fragment",
            "https://antigravity.google.com/r/test?redirect=https%3A%2F%2Fevil.invalid",
            "https://antigravity.google.com/r/test?p=unexpected",
            "https://antigravity.google.com/r/test\\evil",
            "https://accounts.google.com/AccountChooser?continue=https://accounts.google.com/AccountChooser?continue=https://antigravity.google.com/r/test",
            "https://accounts.google.com/AccountChooser?continue=https://antigravity.google.com/r/test&continue=https://antigravity.google.com/r/other",
        ]{assert!(instance_id(bad).is_none())}
    }

    #[test]
    fn saved_entry_is_host_scoped_validated_and_removable() {
        let db = Connection::open_in_memory().unwrap();
        assert!(saved(&db).unwrap().is_empty());
        assert_eq!(app_key("agy:cli:30:1:root", 1), None);
        assert_eq!(app_key("agy:app:0:1:root", 1), None);
        let keys: BTreeSet<_> = ["agy:app:30:1:a", "agy:app:30:1:b"]
            .iter()
            .filter_map(|s| app_key(s, 1))
            .collect();
        assert_eq!(keys, BTreeSet::from([(1, 30)]));
        persist(&db, (1, 30), Some("first")).unwrap();
        assert_eq!(official_url(&db, 1, 30).unwrap(), format!("{PREFIX}first"));
        // 保存的入口不绑定 PID/代际：旧 PID、新 PID、零值均可读取。
        assert_eq!(official_url(&db, 1, 31).unwrap(), format!("{PREFIX}first"));
        assert_eq!(official_url(&db, 2, 30).unwrap(), format!("{PREFIX}first"));
        assert_eq!(saved_official_url(&db).unwrap(), format!("{PREFIX}first"));
        assert_eq!(official_url(&db, 0, 0).unwrap(), format!("{PREFIX}first"));
        persist(&db, (1, 31), Some("second")).unwrap();
        assert_eq!(saved(&db).unwrap(), BTreeSet::from([(1, 31)]));
        assert_eq!(saved_official_url(&db).unwrap(), format!("{PREFIX}second"));
        // 非法实例 ID 不提供入口，但仍按原值保存诊断行。
        persist(&db, (1, 31), Some("../unsafe")).unwrap();
        assert!(official_url(&db, 1, 31).is_none());
        assert!(saved_official_url(&db).is_none());
        persist(&db, (0, 0), None).unwrap();
        assert!(saved(&db).unwrap().is_empty());
        assert!(saved_official_url(&db).is_none());
    }

    #[test]
    fn agy_r2_saved_app_link_survives_pid_exit() {
        let db = Connection::open_in_memory().unwrap();
        persist(&db, (1, 30), Some("saved-A")).unwrap();
        // D02：官方地址是当前主机的持久网页入口，不绑定原 PID/代际。
        assert_eq!(
            official_url(&db, 2, 31),
            Some(format!("{PREFIX}saved-A")),
            "saved official App link must remain readable after the original PID exited"
        );
    }
}

#[test]
fn agy_p4_t08_url() {
    let url = "https://antigravity.google.com/r/A?p=c%2Fx";
    assert_eq!(cli_locator(url, "x").as_deref(), Some(url));
    assert_eq!(cli_locator(url, "y"), None);
    assert_eq!(instance_id(url).as_deref(), Some("A"));
    for bad in [
        format!("{url}&p=c%2Fx"),
        format!("{url}&authuser=1"),
        format!("{url}#x"),
        format!("{CHOOSER}continue={url}"),
        format!("{url}&continue=https://example.com"),
        url.replace("antigravity.google.com", "example.com"),
        url.replace("https://antigravity.google.com", "http://localhost"),
    ] {
        assert_eq!(cli_locator(&bad, "x"), None);
    }
}

#[test]
fn agy_p4_t08_recheck() {
    let sid = "agy:cli:10:42:x";
    let url = "https://antigravity.google.com/r/A?p=c%2Fx";
    let proof = CliTunnel {
        session: sid.into(),
        born: born_for_test(),
        instance: "A".into(),
    };
    let bound = bind_cli(sid, url, Some(&proof)).unwrap();
    assert_eq!(bound.recheck(Some(&proof)).as_deref(), Some(url));
    assert_eq!(bound.recheck(None), None);
    assert!(bind_cli(sid, url, None).is_none());
    for other in [
        CliTunnel {
            born: proof.born + 1,
            ..proof.clone()
        },
        CliTunnel {
            instance: "B".into(),
            ..proof.clone()
        },
        CliTunnel {
            session: "agy:cli:10:43:x".into(),
            ..proof.clone()
        },
    ] {
        assert_eq!(bound.recheck(Some(&other)), None);
    }
}

#[cfg(test)]
fn born_for_test() -> u64 {
    if cfg!(windows) {
        116444736100000000
    } else {
        10000000
    }
}

fn cli_locator(raw: &str, current: &str) -> Option<String> {
    let instance = direct_id(raw)?;
    let parsed = reqwest::Url::parse(raw).ok()?;
    let mut pairs = parsed.query_pairs();
    let (key, value) = pairs.next()?;
    if !valid_id(current)
        || key != "p"
        || value.strip_prefix("c/")? != current
        || pairs.next().is_some()
        || raw.contains('&')
    {
        return None;
    }
    Some(format!("{PREFIX}{instance}?p=c%2F{current}"))
}

// 只接受独立核实的原窗隧道身份。官方守护服务 status 无法提供它。
#[derive(Clone, PartialEq, Eq)]
struct CliTunnel {
    session: String,
    born: u64,
    instance: String,
}

fn bind_cli(sid: &str, raw: &str, current: Option<&CliTunnel>) -> Option<CliTunnel> {
    let proof = current?;
    let (form, generation, _, root) = crate::monitor::antigravity::parse_session_id(sid)?;
    if form != ProcessForm::Cli
        || proof.session != sid
        || crate::monitor::hook_listener::view::seconds(proof.born) != generation
        || cli_locator(raw, root)? != format!("{PREFIX}{}?p=c%2F{root}", proof.instance)
    {
        return None;
    }
    Some(proof.clone())
}

impl CliTunnel {
    fn recheck(&self, current: Option<&Self>) -> Option<String> {
        if current? != self {
            return None;
        }
        let (_, _, _, root) = crate::monitor::antigravity::parse_session_id(&self.session)?;
        cli_locator(&format!("{PREFIX}{}?p=c%2F{root}", self.instance), root)
    }
}

fn cli_board() -> Result<Vec<(String, String)>, CliDiagnosticStatus> {
    let age = Duration::from_secs(2);
    let scan = || {
        scan_bus::FreshSnapshot::from_snapshot(&scan_bus::ensure_fresh(age, Duration::from_secs(3)))
    };
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    let snap = crate::r6_harness::snapshot().unwrap_or_else(scan);
    #[cfg(not(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")))]
    let snap = scan();
    if snap.degraded || snap.scanned_at.elapsed() > age {
        return Err(CliDiagnosticStatus::BoardUnavailable);
    }
    Ok(snap
        .data
        .sessions
        .iter()
        .filter_map(|s| {
            let (form, _, pid, _) = crate::monitor::antigravity::parse_session_id(&s.id)?;
            (form == ProcessForm::Cli
                && s.form == form
                && pid == s.pid
                && s.agent_type == AgentType::Antigravity)
                .then(|| (s.id.clone(), s.project_path.clone()))
        })
        .collect())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliWindow {
    session_id: String,
    pid: u32,
    project: String,
}

pub(crate) fn cli_windows() -> Vec<CliWindow> {
    let mut rows = cli_board().unwrap_or_default();
    rows.sort_unstable();
    rows.into_iter()
        .filter_map(|(session_id, cwd)| {
            let (_, _, pid, _) = crate::monitor::antigravity::parse_session_id(&session_id)?;
            let project = std::path::Path::new(&cwd)
                .file_name()
                .and_then(|v| v.to_str())
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect();
            Some(CliWindow {
                session_id,
                pid,
                project,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CliDiagnosticStatus {
    Shared,
    BoardUnavailable,
    WindowMissing,
    WindowAmbiguous,
    ProjectUnverified,
    InvalidSelection,
    ProcessUnverified,
    GenerationChanged,
    FrameUnavailable,
    SignaturePending,
    SignatureUnverified,
    WindowChanged,
    ObservationChanged,
    RootMismatch,
    PeerBusy,
    PeerUnverified,
    WorkerUnavailable,
    // 配置前置与可操作诊断（R2 Task 13）：按首个失败条件报告。
    SharedUnset,
    StatuslineMissing,
    StatuslineUserCustom,
    ListenerMissing,
    ListenerVersionMismatch,
    FrameWaiting,
    BodyUnreadable,
    SendChannelMissing,
    ContractUnknown,
    ContractIncompatible,
    // R5 Task 02：独立共享服务健康诊断（无窗口状态帧也可得出）。
    ServiceNotStarted,
    ServiceStarting,
    ServiceChanged,
    ServiceProgramStale,
    ServiceUntrusted,
    ServiceAuthTimeout,
    ServiceAuthRejected,
    ServiceUnreachable,
    WindowNotConnected,
    // R5 Task 04：配置生效时间与旧窗口识别。
    WindowBeforeConfig,
    ObserverNoRecord,
}

#[derive(Serialize)]
pub struct CliDiagnostic {
    status: CliDiagnosticStatus,
    /// 观察器分阶段诊断（脱敏阶段名；缺失不伪造）。区分未调用/解析失败/归属失败/发布失败。
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<&'static str>,
    /// R5 Task 02：独立共享服务健康结论（与窗口状态分开表达；缺失不伪造）。
    #[serde(rename = "serviceState", skip_serializing_if = "Option::is_none")]
    service_state: Option<&'static str>,
}
impl CliDiagnostic {
    pub(crate) fn status(&self) -> CliDiagnosticStatus {
        self.status
    }
    pub(crate) fn service_state(&self) -> Option<&'static str> {
        self.service_state
    }
}

/// 指定窗口的观察器阶段（无窗口归属或 pid/born 不符返回 None）。
pub(crate) fn observer_stage_for_window(
    events_dir: &std::path::Path,
    pid: u32,
    born: u64,
) -> Option<String> {
    crate::monitor::hook_listener::view::read_window_stage(events_dir, pid, born)
}

pub(crate) fn observer_stage_for_diag(status: CliDiagnosticStatus) -> Option<&'static str> {
    match status {
        CliDiagnosticStatus::FrameWaiting => Some("unobserved"),
        _ => None,
    }
}

/// 读取 helper 落盘的最近阶段（不含正文/路径）。文件缺失表示尚无调用记录。
fn observer_stage_value(s: &str) -> Option<&'static str> {
    match s {
        "invoked" => Some("invoked"),
        "parse_failed" => Some("parse_failed"),
        "origin_failed" => Some("origin_failed"),
        "published" => Some("published"),
        "publish_failed" => Some("publish_failed"),
        "publish_lock_timeout" => Some("publish_lock_timeout"),
        "publish_skipped_stale" => Some("publish_skipped_stale"),
        "statusline_fields_invalid" => Some("statusline_fields_invalid"),
        "hook_payload" => Some("hook_payload"),
        _ => None,
    }
}

fn observer_stage(events_dir: &std::path::Path) -> Option<&'static str> {
    let raw = std::fs::read_to_string(crate::monitor::hook_listener::view::stage_file(events_dir))
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    match v.get("stage")?.as_str()? {
        "invoked" => Some("invoked"),
        "parse_failed" => Some("parse_failed"),
        "origin_failed" => Some("origin_failed"),
        "published" => Some("published"),
        "publish_failed" => Some("publish_failed"),
        "hook_payload" => Some("hook_payload"),
        _ => None,
    }
}

fn cli_window_path(
    sid: &str,
    board: Result<Vec<(String, String)>, CliDiagnosticStatus>,
) -> Result<String, CliDiagnosticStatus> {
    use CliDiagnosticStatus::*;
    let (form, _, pid, _) =
        crate::monitor::antigravity::parse_session_id(sid).ok_or(InvalidSelection)?;
    if form != ProcessForm::Cli {
        return Err(InvalidSelection);
    }
    let mut rows = board?.into_iter().filter(|(id, _)| {
        crate::monitor::antigravity::parse_session_id(id)
            .is_some_and(|(_, _, other, _)| other == pid)
    });
    let (id, cwd) = rows.next().ok_or(WindowMissing)?;
    if rows.next().is_some() {
        return Err(WindowAmbiguous);
    }
    if id != sid {
        return Err(WindowChanged);
    }
    if !std::path::Path::new(&cwd).is_absolute() {
        return Err(ProjectUnverified);
    }
    Ok(cwd)
}

#[cfg(test)]
fn unique_cli(sid: &str, board: Vec<(String, String)>) -> Option<String> {
    cli_window_path(sid, Ok(board)).ok()
}

type CheckedCli = (crate::monitor::antigravity::statusline::ViewFrame, String);

fn selected(sid: &str) -> Result<CheckedCli, CliDiagnosticStatus> {
    use crate::monitor::antigravity::statusline::{diagnose_live_view, ViewRefusal};
    use CliDiagnosticStatus::*;
    let (form, generation, pid, root) =
        crate::monitor::antigravity::parse_session_id(sid).ok_or(InvalidSelection)?;
    if form != ProcessForm::Cli {
        return Err(InvalidSelection);
    }
    let cwd = cli_window_path(sid, cli_board())?;
    let dir = crate::monitor::hook_listener::default_events_dir();
    let view = diagnose_live_view(&dir, pid, generation).map_err(|refusal| match refusal {
        ViewRefusal::ProcessUnverified => ProcessUnverified,
        ViewRefusal::GenerationChanged => GenerationChanged,
        ViewRefusal::FrameUnavailable => FrameUnavailable,
        ViewRefusal::SignaturePending => SignaturePending,
        ViewRefusal::SignatureUnverified => SignatureUnverified,
        ViewRefusal::WindowChanged => WindowChanged,
        ViewRefusal::ObservationChanged => ObservationChanged,
        ViewRefusal::FrameBlocked | ViewRefusal::FrameInvalid | ViewRefusal::FrameUnreadable => {
            FrameUnavailable
        }
    })?;
    if view.pid != pid || view.frame.conversation_id != root {
        return Err(RootMismatch);
    }
    Ok((view, cwd))
}

/// 配置前置诊断（纯函数，测试注入）：按共享配置 → 状态行 → 监听器顺序返回首个失败。
/// 只报告首个失败条件；全部通过返回 Ok。
pub(crate) fn preflight_status(
    shared_mode: &str,
    statusline_state: &str,
    listener_state: &str,
) -> Result<(), CliDiagnosticStatus> {
    use CliDiagnosticStatus::*;
    if !matches!(shared_mode, "attach" | "auto-start") {
        return Err(SharedUnset);
    }
    match statusline_state {
        "userCustom" => return Err(StatuslineUserCustom),
        "managed" => {}
        _ => return Err(StatuslineMissing),
    }
    match listener_state {
        "present" => Ok(()),
        "versionMismatch" => Err(ListenerVersionMismatch),
        _ => Err(ListenerMissing),
    }
}

/// 监听器文件状态：缺失 / 与随包候选不一致（版本不匹配） / 正常。
/// `bundled` 为当前程序同目录下的候选 helper（不存在时不比较）。
pub(crate) fn listener_state(
    installed: &std::path::Path,
    bundled: Option<&std::path::Path>,
) -> &'static str {
    if !installed.is_file() {
        return "missing";
    }
    if let Some(bundled) = bundled.filter(|b| b.is_file()) {
        let same = std::fs::read(installed).ok() == std::fs::read(bundled).ok();
        if !same {
            return "versionMismatch";
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(installed)
            .map(|m| m.permissions().mode() & 0o111 == 0)
            .unwrap_or(true)
        {
            return "notExecutable";
        }
    }
    "present"
}

pub(crate) fn local_preflight(home: &std::path::Path) -> Result<(), CliDiagnosticStatus> {
    let shared = crate::services::antigravity_control::config::read_mode_in(home)
        .unwrap_or_else(|_| "unset".into());
    let helper = crate::services::antigravity_cli_setup::installed_helper_for_home(home);
    let statusline_cfg = crate::monitor::antigravity::statusline::statusline_config_path(home);
    let statusline = crate::monitor::antigravity::statusline::statusline_config_state_in_file(
        &statusline_cfg,
        &helper,
    )
    .as_str();
    let bundled = std::env::current_exe().ok().and_then(|exe| {
        let name = if cfg!(windows) {
            "tuvis-hook-listener.exe"
        } else {
            "tuvis-hook-listener"
        };
        let p = exe.parent()?.join(name);
        p.is_file().then_some(p)
    });
    let listener = listener_state(&helper, bundled.as_deref());
    preflight_status(&shared, statusline, listener)
}

async fn observe_cli(sid: String) -> Result<CheckedCli, CliDiagnosticStatus> {
    tauri::async_runtime::spawn_blocking(move || selected(&sid))
        .await
        .map_err(|_| CliDiagnosticStatus::WorkerUnavailable)?
}

async fn current_cli(sid: String) -> Option<CheckedCli> {
    observe_cli(sid).await.ok()
}

use crate::services::antigravity_control::peer::ServiceHealth;

async fn diagnosis(
    sid: String,
    snapshot: &mut Option<ServiceHealth>,
) -> (Result<(), CliDiagnosticStatus>, Option<&'static str>) {
    use crate::services::antigravity_control::peer;
    use crate::services::antigravity_remote::service_health::ServiceDiagnosis as S;
    use CliDiagnosticStatus::*;
    let map_service = |s: S, connected: bool| -> CliDiagnosticStatus {
        match s {
            S::ProgramStale => ServiceProgramStale,
            S::Untrusted => ServiceUntrusted,
            S::AuthTimeout => ServiceAuthTimeout,
            S::AuthRejected => ServiceAuthRejected,
            S::Unreachable => ServiceUnreachable,
            S::NotStarted => ServiceNotStarted,
            S::Starting => ServiceStarting,
            S::Healthy if connected => Shared,
            S::Changed => ServiceChanged,
            S::Healthy => WindowNotConnected,
        }
    };
    // 先给出可操作的配置前置诊断（共享未配置 / 状态行缺失 / 监听器缺失或版本不符）。
    let Some(home) = dirs::home_dir() else {
        return (Err(WorkerUnavailable), None);
    };
    let home_for_window = home.clone();
    let pre = match tauri::async_runtime::spawn_blocking(move || local_preflight(&home)).await {
        Ok(v) => v,
        Err(_) => return (Err(WorkerUnavailable), None),
    };
    if let Err(e) = pre {
        return (Err(e), None);
    }
    let before = match observe_cli(sid.clone()).await {
        Ok(v) => v,
        Err(FrameUnavailable) => {
            // 没有状态帧也必须独立检查共享服务，不能永远只报等待帧。
            let health = snapshot.insert(peer::check_service_health().await);
            let state = health.diagnosis.service;
            let code = service_state_code(state);
            let window_obs = match crate::monitor::antigravity::parse_session_id(&sid) {
                Some((_, generation, pid, root)) => {
                    let view_proc = crate::monitor::hook_listener::view::process(pid).filter(|p| {
                        crate::monitor::hook_listener::view::seconds(p.born) == generation
                    });
                    let born_ms = view_proc
                        .as_ref()
                        .map(|p| crate::monitor::hook_listener::view::born_unix_ms(p.born));
                    missing_window_observation(&home_for_window, root, born_ms)
                }
                None => {
                    crate::services::antigravity_remote::service_health::WindowObservation::Unknown
                }
            };
            let status = if state == S::Healthy {
                match window_obs {
                    crate::services::antigravity_remote::service_health::WindowObservation::OldWindow => {
                        WindowBeforeConfig
                    }
                    crate::services::antigravity_remote::service_health::WindowObservation::ObserverMissing => {
                        ObserverNoRecord
                    }
                    crate::services::antigravity_remote::service_health::WindowObservation::Unknown => {
                        FrameUnavailable
                    }
                    _ => FrameWaiting,
                }
            } else {
                map_service(state, false)
            };
            return (Err(status), Some(code));
        }
        Err(other) => return (Err(other), None),
    };
    let health = snapshot.insert(
        peer::check_service_health_for_window(&before.0, std::path::Path::new(&before.1)).await,
    );
    // A failure to resolve the peer is only diagnostic evidence for this
    // same window; do not report earlier window proof after a replacement.
    let after = match observe_cli(sid.clone()).await {
        Ok(v) => v,
        Err(e) => return (Err(e), None),
    };
    if let Err(e) = recheck_cli(&before, &after) {
        return (Err(e), None);
    }
    match health.bound.as_ref() {
        Some(bound) => {
            // 正文归属已可靠核实：检查该原会话主 transcript 是否存在；读取能力与发送独立。
            if let Some((_, _, _, root)) = crate::monitor::antigravity::parse_session_id(&sid) {
                let home = match dirs::home_dir() {
                    Some(h) => h,
                    None => return (Err(WorkerUnavailable), Some(service_state_code(S::Healthy))),
                };
                let transcript_root = home.join(".gemini").join("antigravity-cli");
                let exists = crate::monitor::antigravity::transcript::file(&transcript_root, root)
                    .ok()
                    .flatten()
                    .is_some();
                if !exists {
                    return (Err(BodyUnreadable), Some(service_state_code(S::Healthy)));
                }
            }
            // 非 macOS/Windows 尚无已验证发送通道：正文可读后如实报告发送缺口。
            if !cfg!(any(target_os = "macos", windows)) {
                return (
                    Err(SendChannelMissing),
                    Some(service_state_code(S::Healthy)),
                );
            }
            use crate::services::antigravity_control::{
                evidence::{self, Compatibility},
                Operation,
            };
            let launch = evidence::configured_launch(bound);
            let verdict = match evidence::observed_contract(bound, launch, Operation::Send) {
                Compatibility::Unknown => Err(ContractUnknown),
                Compatibility::Incompatible => Err(ContractIncompatible),
                Compatibility::DevOnly | Compatibility::Verified => Ok(()),
            };
            (verdict, Some(service_state_code(S::Healthy)))
        }
        None => {
            let state = health.diagnosis.service;
            let connected = health.diagnosis.connected;
            let mapped = match map_service(state, connected) {
                // 严格资格（含服务代际/旧帧）未通过时不能回报 Shared。
                Shared => PeerUnverified,
                WindowNotConnected if health.observation.client_connected != Some(false) => {
                    PeerUnverified
                }
                other => other,
            };
            (Err(mapped), Some(service_state_code(state)))
        }
    }
}

/// 只消费同根正式步骤。完成的输入仍可能在等回复，缺失、残缺和冲突不推断为正在连接。
fn transcript_first_turn_completed(home: &std::path::Path, root: &str) -> Option<bool> {
    use crate::monitor::{antigravity::transcript as t, hook_listener::view};
    let gemini = home.join(".gemini");
    view::check_dir(&gemini, false).ok()?;
    let path = t::file(&gemini.join("antigravity-cli"), root).ok()??;
    let bytes = view::read_limited(&path, 128 * 1024).ok()?;
    let record = t::normalize_jsonl(
        &bytes,
        0,
        t::RecordScope {
            root,
            form: ProcessForm::Cli,
        },
        t::ScanLimits::default(),
    )
    .ok()?;
    if record.partial_tail {
        return None;
    }
    let mut input = None;
    for step in record.steps {
        let row = &step.value;
        match t::step_type(row) {
            "USER_INPUT" | "USER_MESSAGE" => {
                let body = t::visible_text(row)?;
                if body.trim().is_empty() || input.is_some() {
                    return None;
                }
                if !t::completed(row) {
                    return None;
                }
                input = Some(step.index);
            }
            "PLANNER_RESPONSE" | "ASSISTANT_MESSAGE" if input.is_some() => {
                if step.index <= input?
                    || row.get("thought").and_then(serde_json::Value::as_bool) == Some(true)
                {
                    continue;
                }
                if !t::completed(row) {
                    return None;
                }
                if t::visible_text(row)?.trim().is_empty() {
                    return None;
                }
                return Some(true);
            }
            _ => {}
        }
    }
    input.map(|_| false)
}

pub(crate) fn missing_window_observation(
    home: &std::path::Path,
    root: &str,
    born: Option<i64>,
) -> service_health::WindowObservation {
    use crate::services::antigravity_cli_setup as setup;
    use service_health::WindowObservation as W;
    let initial = setup::verified_window_state(home, born);
    if initial != W::Connecting {
        return initial;
    }
    match transcript_first_turn_completed(home, root) {
        Some(true) => W::ObserverMissing,
        Some(false) => W::Connecting,
        None => W::Unknown,
    }
}

use crate::services::antigravity_remote::service_health::service_state_code;

pub(crate) async fn diagnose_cli(sid: String) -> CliDiagnostic {
    diagnose_with_health(sid).await.0
}

pub(crate) async fn diagnose_with_health(sid: String) -> (CliDiagnostic, Option<ServiceHealth>) {
    let events_dir = crate::monitor::hook_listener::default_events_dir();
    let window_stage = crate::commands::antigravity::sid_window_stage(&sid);
    let stage = window_stage
        .as_deref()
        .and_then(|s| observer_stage_value(s))
        .or_else(|| {
            observer_stage(&events_dir)
                .filter(|_| crate::monitor::antigravity::parse_session_id(&sid).is_none())
        });
    let mut snapshot = None;
    let (result, service_state) = Box::pin(diagnosis(sid, &mut snapshot)).await;
    let status = result.err().unwrap_or(CliDiagnosticStatus::Shared);
    // 脱敏后端日志：只记录诊断状态与观察器阶段，不记录正文、ID 或路径。
    log::debug!("antigravity cli diagnosis status={status:?} stage={stage:?}");
    if status != CliDiagnosticStatus::Shared {
        log::warn!("antigravity cli diagnosis failed status={status:?} stage={stage:?}");
    }
    (
        CliDiagnostic {
            status,
            stage,
            service_state,
        },
        snapshot,
    )
}

pub(crate) async fn check_cli(sid: String) -> Option<&'static str> {
    matches!(
        diagnose_cli(sid).await.status(),
        CliDiagnosticStatus::Shared
            | CliDiagnosticStatus::ContractUnknown
            | CliDiagnosticStatus::ContractIncompatible
    )
    .then_some("shared")
}

fn recheck_cli(before: &CheckedCli, after: &CheckedCli) -> Result<(), CliDiagnosticStatus> {
    use CliDiagnosticStatus::*;
    // 稳定身份（进程、精确出生、原会话根、宿主代际与工作目录）变化才使窗口失效；
    // 同一窗口的状态行普通刷新（order/ts/状态字段）只更新观察值，不当作窗口变化。
    if !before.0.same_window(&after.0) || before.1 != after.1 {
        return Err(WindowChanged);
    }
    // 观察顺序倒退说明迟到旧帧，不覆盖当前可信观察。
    if after.0.order < before.0.order {
        return Err(ObservationChanged);
    }
    Ok(())
}

#[cfg(test)]
fn checked_cli(before: &CheckedCli, after: Option<CheckedCli>) -> Option<&'static str> {
    recheck_cli(before, after.as_ref()?).ok().map(|()| "shared")
}

#[derive(Default)]
struct CliHandoff(std::collections::HashMap<String, CliTunnel>);

impl CliHandoff {
    fn change(
        &mut self,
        sid: &str,
        url: Option<&str>,
        proof: Option<&CliTunnel>,
    ) -> Result<(), String> {
        if let Some(raw) = url {
            let entry = bind_cli(sid, raw, proof).ok_or_else(|| "unverified".to_owned())?;
            self.0.insert(sid.into(), entry);
        } else {
            self.0.remove(sid);
        }
        Ok(())
    }

    fn url(&mut self, sid: &str, proof: Option<&CliTunnel>) -> Option<String> {
        let result = self.0.get(sid)?.recheck(proof);
        if result.is_none() {
            self.0.remove(sid);
        }
        result
    }
}

struct OfficialChannel {
    observe: fn(&str) -> Option<CliTunnel>,
    bindings: std::sync::Mutex<CliHandoff>,
}

// 官方守护进程不能证明交互窗口的开关、实例与落点。未取得独立证据前不注册。
static OFFICIAL_CLI: Option<OfficialChannel> = None;

pub(crate) fn cli_official_url(sid: &str, born: u64) -> Option<String> {
    let channel = OFFICIAL_CLI.as_ref()?;
    let proof = (channel.observe)(sid).filter(|v| v.born == born);
    channel.bindings.lock().ok()?.url(sid, proof.as_ref())
}

pub(crate) async fn change_cli(sid: String, url: Option<String>) -> Result<(), String> {
    let invalid = || "unverified".to_owned();
    let (form, _, _, root) =
        crate::monitor::antigravity::parse_session_id(&sid).ok_or_else(invalid)?;
    if form != ProcessForm::Cli {
        return Err(invalid());
    }
    if let Some(raw) = &url {
        cli_locator(raw, root).ok_or_else(invalid)?;
    }
    let channel = OFFICIAL_CLI.as_ref().ok_or_else(invalid)?;
    let proof = if url.is_some() {
        let (view, _) = current_cli(sid.clone()).await.ok_or_else(invalid)?;
        (channel.observe)(&sid).filter(|v| v.born == view.born)
    } else {
        None
    };
    channel
        .bindings
        .lock()
        .map_err(|_| invalid())?
        .change(&sid, url.as_deref(), proof.as_ref())
}

#[test]
fn agy_p4_t08_channel() {
    let sid = "agy:cli:10:42:x";
    let url = "https://antigravity.google.com/r/A?p=c%2Fx";
    let proof = CliTunnel {
        session: sid.into(),
        born: born_for_test(),
        instance: "A".into(),
    };
    let mut channel = CliHandoff::default();
    assert!(channel.change(sid, Some(url), None).is_err());
    assert!(channel.url(sid, Some(&proof)).is_none());
    channel.change(sid, Some(url), Some(&proof)).unwrap();
    assert_eq!(channel.url(sid, Some(&proof)).as_deref(), Some(url));
    assert!(channel.url("agy:cli:10:43:x", Some(&proof)).is_none());
    assert!(channel.url(sid, None).is_none());
    assert!(channel.url(sid, Some(&proof)).is_none());
}

#[test]
fn agy_p4_t29_cli_duplicate_window_fails_closed() {
    let project = if cfg!(windows) {
        r"C:\project"
    } else {
        "/project"
    };
    let one = ("agy:cli:100:17:a".to_owned(), project.to_owned());
    let other = ("agy:cli:100:17:b".to_owned(), "/project".to_owned());
    assert!(unique_cli(&one.0, vec![one.clone(), other]).is_none());
    assert!(unique_cli(&one.0, vec![one.clone(), one.clone()]).is_none());
    assert_eq!(unique_cli(&one.0, vec![one.clone()]), Some(one.1.clone()));
}

#[test]
fn agy_p4_t29_cli_recheck() {
    use crate::monitor::antigravity::statusline::ViewFrame;
    let before = (
        ViewFrame {
            pid: 17,
            born: 100,
            order: 101,
            frame: serde_json::from_value(
                serde_json::json!({"conversationId":"a","ts":101,"generationTs":100}),
            )
            .unwrap(),
        },
        String::from("/a"),
    );
    assert_eq!(checked_cli(&before, Some(before.clone())), Some("shared"));
    assert_eq!(checked_cli(&before, None), None);
    // 普通状态行刷新（order/ts 前进）保持同一窗口，不使原窗失效。
    let mut refreshed = before.clone();
    refreshed.0.order += 1;
    refreshed.0.frame.ts += 1;
    assert_eq!(recheck_cli(&before, &refreshed), Ok(()));
    assert_eq!(checked_cli(&before, Some(refreshed)), Some("shared"));
    for index in 0..4 {
        let mut after = before.clone();
        match index {
            0 => after.0.frame.conversation_id = "b".into(),
            1 => after.0.born += 1,
            2 => after.0.order -= 1,
            _ => after.1 = "/b".into(),
        }
        assert_eq!(
            recheck_cli(&before, &after),
            Err(if index == 2 {
                CliDiagnosticStatus::ObservationChanged
            } else {
                CliDiagnosticStatus::WindowChanged
            }),
        );
        assert_eq!(checked_cli(&before, Some(after)), None);
    }
}

#[test]
fn agy_cli_diagnosis_marks_first_window_failure() {
    use CliDiagnosticStatus::*;
    let sid = "agy:cli:100:17:a";
    let project = if cfg!(windows) {
        r"C:\project"
    } else {
        "/project"
    };
    let selected = (sid.to_owned(), project.to_owned());
    let other = ("agy:cli:100:17:b".to_owned(), "/elsewhere".to_owned());
    assert_eq!(
        cli_window_path(sid, Err(BoardUnavailable)),
        Err(BoardUnavailable)
    );
    assert_eq!(
        cli_window_path("invalid", Ok(vec![])),
        Err(InvalidSelection)
    );
    assert_eq!(cli_window_path(sid, Ok(vec![])), Err(WindowMissing));
    assert_eq!(
        cli_window_path(sid, Ok(vec![other.clone()])),
        Err(WindowChanged)
    );
    assert_eq!(
        cli_window_path(sid, Ok(vec![selected.clone(), other])),
        Err(WindowAmbiguous)
    );
    assert_eq!(
        cli_window_path(sid, Ok(vec![(sid.to_owned(), "relative".to_owned())])),
        Err(ProjectUnverified)
    );
    assert_eq!(
        cli_window_path(sid, Ok(vec![selected])),
        Ok(project.to_owned())
    );
}

#[test]
fn agy_cli_diagnosis_serializes_only_the_classification() {
    use CliDiagnosticStatus::*;
    for (state, expected) in [
        (SignaturePending, "signature_pending"),
        (RootMismatch, "root_mismatch"),
        (PeerBusy, "peer_busy"),
        (PeerUnverified, "peer_unverified"),
        (WindowChanged, "window_changed"),
        (ObservationChanged, "observation_changed"),
        (Shared, "shared"),
        (SharedUnset, "shared_unset"),
        (StatuslineMissing, "statusline_missing"),
        (StatuslineUserCustom, "statusline_user_custom"),
        (ListenerMissing, "listener_missing"),
        (ListenerVersionMismatch, "listener_version_mismatch"),
        (FrameWaiting, "frame_waiting"),
        (BodyUnreadable, "body_unreadable"),
        (SendChannelMissing, "send_channel_missing"),
    ] {
        let wire = serde_json::to_value(CliDiagnostic {
            status: state,
            stage: None,
            service_state: None,
        })
        .unwrap();
        assert_eq!(wire, serde_json::json!({ "status": expected }));
    }
}

#[cfg(test)]
mod cli_preflight_tests {
    use super::*;

    #[test]
    fn agy_r2_preflight_reports_first_failure_in_order() {
        use CliDiagnosticStatus::*;
        assert_eq!(
            preflight_status("unset", "missing", "missing"),
            Err(SharedUnset)
        );
        assert_eq!(
            preflight_status("off", "managed", "present"),
            Err(SharedUnset)
        );
        assert_eq!(
            preflight_status("auto-start", "missing", "present"),
            Err(StatuslineMissing)
        );
        assert_eq!(
            preflight_status("auto-start", "userCustom", "present"),
            Err(StatuslineUserCustom)
        );
        assert_eq!(
            preflight_status("auto-start", "managed", "missing"),
            Err(ListenerMissing)
        );
        assert_eq!(
            preflight_status("auto-start", "managed", "versionMismatch"),
            Err(ListenerVersionMismatch)
        );
        assert_eq!(preflight_status("auto-start", "managed", "present"), Ok(()));
        assert_eq!(preflight_status("attach", "managed", "present"), Ok(()));
    }

    #[test]
    fn agy_r2_listener_state_distinguishes_missing_and_version_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("tuvis-hook-listener");
        let bundled = dir.path().join("bundled");
        assert_eq!(listener_state(&installed, Some(&bundled)), "missing");
        std::fs::write(&installed, b"v1").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&installed, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(listener_state(&installed, Some(&bundled)), "present");
        std::fs::write(&bundled, b"v2").unwrap();
        assert_eq!(
            listener_state(&installed, Some(&bundled)),
            "versionMismatch"
        );
        std::fs::write(&installed, b"v2").unwrap();
        assert_eq!(listener_state(&installed, Some(&bundled)), "present");
    }
}
