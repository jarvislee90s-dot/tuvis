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

pub(crate) fn official_url(conn: &Connection, pid: u32, generation: u64) -> Option<String> {
    let id: String = conn
        .query_row(
            "SELECT instance_id FROM antigravity_remote WHERE pid=?1 AND generation=?2",
            (pid, i64::try_from(generation).ok()?),
            |r| r.get(0),
        )
        .optional()
        .ok()??;
    (pid != 0 && generation != 0 && valid_id(&id)).then(|| format!("{PREFIX}{id}"))
}

fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS antigravity_remote(slot INTEGER PRIMARY KEY CHECK(slot=1), pid INTEGER NOT NULL, generation INTEGER NOT NULL, instance_id TEXT NOT NULL)")
}

fn persist(conn: &Connection, key: Key, id: Option<&str>) -> rusqlite::Result<()> {
    let generation = i64::try_from(key.1).map_err(|_| rusqlite::Error::InvalidQuery)?;
    init(conn)?;
    if let Some(id) = id {
        conn.execute("INSERT OR REPLACE INTO antigravity_remote(slot,pid,generation,instance_id) VALUES(1,?1,?2,?3)",(key.0,generation,id))?;
    } else {
        conn.execute(
            "DELETE FROM antigravity_remote WHERE pid=?1 AND generation=?2",
            (key.0, generation),
        )?;
    }
    Ok(())
}

fn saved(conn: &Connection) -> rusqlite::Result<BTreeSet<Key>> {
    if !conn.table_exists(None, "antigravity_remote")? {
        return Ok(BTreeSet::new());
    }
    let mut stmt = conn.prepare("SELECT pid,generation FROM antigravity_remote")?;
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

pub fn list() -> Result<Vec<Instance>, &'static str> {
    let active: BTreeSet<_> = board()
        .into_iter()
        .filter(|&(pid, generation)| live_app(pid, generation))
        .collect();
    let conn = crate::database::connection::DB
        .lock()
        .map_err(|_| DB_ERROR)?;
    let keys = saved(&conn).map_err(|_| DB_ERROR)?;
    Ok(active
        .union(&keys)
        .map(|&(pid, generation)| Instance {
            pid,
            generation,
            live: active.contains(&(pid, generation)),
            official_url: official_url(&conn, pid, generation),
        })
        .collect())
}

pub fn change(pid: u32, generation: u64, url: Option<String>) -> Result<(), &'static str> {
    let id = if let Some(raw) = url {
        let id = instance_id(&raw).ok_or("invalid")?;
        if !board().contains(&(pid, generation)) || !live_app(pid, generation) {
            return Err("stale");
        }
        Some(id)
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
    fn binding_is_single_generation_scoped_and_removable_after_exit() {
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
        assert!(official_url(&db, 1, 31).is_none());
        assert!(official_url(&db, 2, 30).is_none());
        persist(&db, (1, 31), Some("second")).unwrap();
        persist(&db, (1, 30), None).unwrap();
        assert_eq!(saved(&db).unwrap(), BTreeSet::from([(1, 31)]));
        persist(&db, (1, 31), Some("../unsafe")).unwrap();
        assert!(official_url(&db, 1, 31).is_none());
        persist(&db, (1, 31), None).unwrap();
        assert!(saved(&db).unwrap().is_empty());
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
    let snap = scan_bus::ensure_fresh(age, Duration::from_secs(3));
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
enum CliDiagnosticStatus {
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
}

#[derive(Serialize)]
pub struct CliDiagnostic {
    status: CliDiagnosticStatus,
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
    })?;
    if view.pid != pid || view.frame.conversation_id != root {
        return Err(RootMismatch);
    }
    Ok((view, cwd))
}

async fn observe_cli(sid: String) -> Result<CheckedCli, CliDiagnosticStatus> {
    tauri::async_runtime::spawn_blocking(move || selected(&sid))
        .await
        .map_err(|_| CliDiagnosticStatus::WorkerUnavailable)?
}

async fn current_cli(sid: String) -> Option<CheckedCli> {
    observe_cli(sid).await.ok()
}

async fn diagnosis(sid: String) -> Result<(), CliDiagnosticStatus> {
    use CliDiagnosticStatus::*;
    let before = observe_cli(sid.clone()).await?;
    let peer = crate::services::antigravity_control::peer::resolve(
        &before.0,
        std::path::Path::new(&before.1),
    )
    .await;
    // A failure to resolve the peer is only diagnostic evidence for this
    // same window; do not report earlier window proof after a replacement.
    let after = observe_cli(sid).await?;
    recheck_cli(&before, &after)?;
    match peer {
        Ok(_) => Ok(()),
        Err("peer_busy") => Err(PeerBusy),
        Err(_) => Err(PeerUnverified),
    }
}

pub(crate) async fn diagnose_cli(sid: String) -> CliDiagnostic {
    CliDiagnostic {
        status: diagnosis(sid)
            .await
            .err()
            .unwrap_or(CliDiagnosticStatus::Shared),
    }
}

pub(crate) async fn check_cli(sid: String) -> Option<&'static str> {
    diagnosis(sid).await.ok().map(|()| "shared")
}

fn recheck_cli(before: &CheckedCli, after: &CheckedCli) -> Result<(), CliDiagnosticStatus> {
    use CliDiagnosticStatus::*;
    if (
        before.0.pid,
        before.0.born,
        &before.0.frame.conversation_id,
        &before.1,
    ) != (
        after.0.pid,
        after.0.born,
        &after.0.frame.conversation_id,
        &after.1,
    ) {
        return Err(WindowChanged);
    }
    if before != after {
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
    for index in 0..4 {
        let mut after = before.clone();
        match index {
            0 => after.0.frame.conversation_id = "b".into(),
            1 => after.0.born += 1,
            2 => after.0.order += 1,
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
    ] {
        let wire = serde_json::to_value(CliDiagnostic { status: state }).unwrap();
        assert_eq!(wire, serde_json::json!({ "status": expected }));
    }
}
