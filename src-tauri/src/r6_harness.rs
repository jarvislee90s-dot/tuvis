//! 仅测试二进制可进入的 macOS 子进程装配。进程出生、文件身份、lsof、
//! SQLite、配对、路由与资格判定走产品路径。替身只提供受控宿主与外部命令输出。
use super::{
    antigravity_control::{dispatch, runtime::Listener},
    pairing, pin, server,
};
use crate::{
    adapter::scan_bus::FreshSnapshot,
    commands::antigravity as commands,
    database::{
        connection::{app_data_home, DB},
        dao::{agent_tool, antigravity_control as ledger, settings},
    },
    monitor::{
        antigravity::{statusline, transcript},
        hook_listener::{self, view},
    },
    services::{
        antigravity_cli_setup as setup,
        antigravity_control::{config, transport},
        antigravity_quota as quota, antigravity_remote,
    },
};
use axum::{body::Body, extract::ConnectInfo, http::Request, Router};
use serde_json::{json, Value};
use std::{
    cell::Cell,
    env, fs,
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Barrier, OnceLock,
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShadowCase {
    Pretool,
    SettingsDrift,
    AppHistory,
    HideMeta,
    HideRegister,
    HideLaunch,
    HideView,
    HideRegistered,
    Auto,
    Attach,
    Server,
    Agent,
    ServerAgent,
    ImplicitAgent,
    Independent,
    GrantAba,
    GrantView,
    GrantRegister,
    GrantLaunch,
    ServiceErrors,
    BusyContract,
    BusyTurn,
    Peer1,
    Peer2,
    Peer3,
    Peer4,
    Peer5,
    Peer6,
    Peer7,
    Peer8,
    Peer9,
    ExplicitServer,
    AgentView,
    LongQuiet,
    Override,
    TwoRoots,
    OtherWindow,
    DeliveryBirth,
    PartialScan,
    TurnOrder,
    NineStates,
    SplitOps,
    DirectDenial,
    Baseline,
    Watchdog,
    Settings,
    Post,
    Launch,
    Intent,
    Link,
    SlowSetup,
    BusySetup,
    LockTrace,
    Flow,
    Watermark,
    Revoke,
}
#[path = "r6_harness/browser.rs"]
pub(crate) mod browser;
#[path = "r6_harness/cuts.rs"]
mod cuts;
#[path = "r6_harness/g1.rs"]
pub(crate) mod g1;

struct Shadow {
    case: ShadowCase,
    home: PathBuf,
    pid: u32,
    born: u64,
    service: u32,
    addr: SocketAddr,
    windows: AtomicUsize,
    barrier: Barrier,
    pause: AtomicBool,
}
static WINDOW_B: OnceLock<(u32, u64)> = OnceLock::new();
static SHADOW: OnceLock<Shadow> = OnceLock::new();
fn shadow() -> &'static Shadow {
    SHADOW.get().unwrap()
}
pub(crate) fn active() -> bool {
    SHADOW.get().is_some() || pretool::active()
}
fn stage(s: &'static str) {
    println!("R6|{s}");
}
// 仅父测试创建的已知同一测试程序副本可以模拟旧服务的签名。
pub(crate) fn is_service_image(path: &Path) -> bool {
    SHADOW.get().is_some()
        && matches!(
            shadow().case,
            ShadowCase::Peer2 | ShadowCase::ExplicitServer | ShadowCase::AgentView
        )
        && path == shadow().home.join(".local/bin/agy.1700000000000000000.old")
        && view::process(shadow().service).is_some_and(|p| p.exe == path)
}
pub(crate) fn is_host_image(path: &Path) -> bool {
    if pretool::active() {
        return pretool::is_host_image(path);
    }
    active()
        && path == shadow().home.join(".local/bin/agy")
        && env::current_exe().is_ok_and(|p| p == path)
}
// 计数点放在实际外部服务检查边界，不把 IPC 受理或回包当成探测开始和结束。
static ACTIVE_PROBES: AtomicUsize = AtomicUsize::new(0);
static PEAK_PROBES: AtomicUsize = AtomicUsize::new(0);
static TOTAL_PROBES: AtomicUsize = AtomicUsize::new(0);
struct Probe;
impl Probe {
    fn enter() -> Self {
        let active = ACTIVE_PROBES.fetch_add(1, Ordering::SeqCst) + 1;
        let peak = PEAK_PROBES.fetch_max(active, Ordering::SeqCst);
        TOTAL_PROBES.fetch_add(1, Ordering::SeqCst);
        if active > peak {
            println!("R6|probe.peak.{active}");
        }
        Self
    }
}
impl Drop for Probe {
    fn drop(&mut self) {
        ACTIVE_PROBES.fetch_sub(1, Ordering::SeqCst);
    }
}

static REPLACEMENT: OnceLock<(u32, SocketAddr)> = OnceLock::new();
pub(crate) fn set_replacement(pid: u32, addr: SocketAddr) {
    let _ = REPLACEMENT.set((pid, addr));
}
static FAULT: AtomicUsize = AtomicUsize::new(0);
pub(crate) fn test_version() -> &'static str {
    if g1::version_164()
        || pretool::active()
        || matches!(
            shadow().case,
            ShadowCase::Peer1
                | ShadowCase::ImplicitAgent
                | ShadowCase::ExplicitServer
                | ShadowCase::AgentView
                | ShadowCase::Peer2
                | ShadowCase::Peer3
                | ShadowCase::Peer4
                | ShadowCase::Peer5
                | ShadowCase::Peer6
                | ShadowCase::Peer7
                | ShadowCase::Peer8
                | ShadowCase::Peer9
        )
    {
        "1.6.4"
    } else {
        "1.5.32"
    }
}
pub(crate) fn test_code_directory() -> Result<Vec<u8>, &'static str> {
    if FAULT.load(Ordering::SeqCst) == 25 {
        return Err("timeout");
    }
    if FAULT.load(Ordering::SeqCst) == 24 {
        return Ok(b"CDHash=unrecognized".to_vec());
    }
    Ok(b"CDHash=24b9b8e10b598e447231db847cf039d4896ba272".to_vec())
}
pub(crate) fn test_help() -> Vec<u8> {
    match FAULT.load(Ordering::SeqCst) {
        20 => FAULT.store(1, Ordering::SeqCst),
        26 => FAULT.store(6, Ordering::SeqCst),
        27 => FAULT.store(5, Ordering::SeqCst),
        28 => FAULT.store(21, Ordering::SeqCst),
        _ => {}
    }
    let raw = "Usage of agy:\n --server Attach to a running shared CLI server (fail if none is running)\n --no-server Run with an embedded language server instead of attaching to or starting a shared server\n --settings Settings for this session only, never saved: a JSON object of settings.json keys, inline or as a file path\n --conversation Resume a previous conversation by ID\n --prompt-interactive Run an initial prompt interactively and continue the session\n";
    match FAULT.load(Ordering::SeqCst) {
        10 => raw.replace("--conversation", "--conversation-id"),
        11 => raw.replace("--prompt-interactive", "--prompt-interactive-other"),
        12 => raw.replace(
            "Run an initial prompt interactively and continue the session",
            "Print a non-interactive response",
        ),
        _ => raw.to_owned(),
    }
    .into_bytes()
}
pub(crate) fn announcement() -> Option<String> {
    let s = SHADOW.get()?;
    if s.case == ShadowCase::Peer8 {
        return None;
    }
    let _probe = matches!(
        s.case,
        ShadowCase::BusySetup | ShadowCase::Peer6 | ShadowCase::Peer7
    )
    .then(Probe::enter);
    if s.pause.swap(false, Ordering::SeqCst) {
        stage("service.paused");
        s.barrier.wait();
        s.barrier.wait();
    }
    let fault = FAULT.load(Ordering::SeqCst);
    match fault {
        3 => return Some("Status: inactive".into()),
        4 => return Some("Status: starting".into()),
        8 => return Some(String::new()),
        _ => {}
    }
    let version = if s.case == ShadowCase::Settings || fault == 31 {
        "1.5.31"
    } else if matches!(
        s.case,
        ShadowCase::Peer2 | ShadowCase::ExplicitServer | ShadowCase::AgentView
    ) {
        "1.6.1"
    } else {
        test_version()
    };
    let (pid, addr) = REPLACEMENT.get().copied().unwrap_or((s.service, s.addr));
    let raw = format!("Status: running\nMode: local\nVersion: {version}\nExecutable: {}\nPID: {}\nAddress: http://{}\nTransport: tcp\nAuth: ok\n",s.home.join(".local/bin/agy").display(),pid,addr);
    Some(match fault {
        1 => raw.replace("Executable: ", "Executable: /other/"),
        2 => format!("{raw}PID: 0\n"),
        5 => raw.replace("Auth: ok", "Auth: timeout"),
        6 => raw.replace("Auth: ok", "Auth: rejected"),
        7 => raw.replace("Auth: ok", "Auth: invented"),
        21 => raw.replace(
            &addr.to_string(),
            &fs::read_to_string(s.home.join("alternate")).unwrap(),
        ),
        22 => raw.replace("Auth: ok", "auth: rejected"),
        23 => raw.replace(&addr.to_string(), "127.0.0.1:1"),
        _ => raw,
    })
}
pub(crate) fn snapshot() -> Option<FreshSnapshot> {
    let s = SHADOW.get()?;
    let sessions = (0..s.windows.load(Ordering::SeqCst))
        .map(|index| {
            let (pid, born, root) = if index == 0 {
                (s.pid, s.born, if s.case == ShadowCase::Pretool { pretool::ROOT } else { "window-a" })
            } else {
                let (pid, born) = WINDOW_B.get().copied().unwrap_or((s.service, s.born));
                (pid, born, "window-b")
            };
            let id = format!("agy:cli:{}:{pid}:{root}", view::seconds(born));
            serde_json::from_value(json!({
            "id":id,"agentType":"antigravity","projectName":"shadow","projectPath":s.home,
            "status":if s.case == ShadowCase::Pretool {"processing"} else {"idle"},"statusUncertain":FAULT.load(Ordering::SeqCst)==30,"lastMessageSubagentReport":false,"flapFromSubagentActivity":false,
            "lastActivityAt":"2026-12-19T01:00:00Z","pid":pid,"cpuUsage":0,"activeSubagentCount":0,
            "form":"cli","jumpSupported":false,"unread":false
        })).unwrap()
        })
        .collect::<Vec<_>>();
    Some(FreshSnapshot {
        version: 1,
        epoch: 1,
        degraded: FAULT.load(Ordering::SeqCst) == 32,
        scanned_at: Instant::now(),
        relay_observations: vec![],
        window_creations: std::iter::once((s.pid, s.born))
            .chain(browser::active().then(|| *WINDOW_B.get().expect("浏览器 B 窗缺失")))
            .collect(),
        data: crate::session::SessionsResponse {
            total_count: sessions.len(),
            sessions,
            waiting_count: 0,
        },
    })
}

thread_local! {static HELD:Cell<bool>=const{Cell::new(false)};}
pub(crate) struct DbSpan;
impl Drop for DbSpan {
    fn drop(&mut self) {
        HELD.set(false);
    }
}
pub(crate) fn held(name: &'static str) -> DbSpan {
    if active() {
        stage(name);
        HELD.set(true);
    }
    DbSpan
}
pub(crate) fn journal_wait() {
    if HELD.get() {
        stage("nested.journal.wait");
        if shadow().case == ShadowCase::Settings {
            // 并发第一读可能已经结束。用另一条真实状态读取确认此时连接已被占用。
            std::thread::spawn(|| {
                stage("nested.status.enter");
                let _ = super::remote_status();
                stage("nested.status.return");
            });
        }
    }
}
pub(crate) fn after_explanation() {
    if let Some(s) = SHADOW.get() {
        if s.case == ShadowCase::HideMeta && s.pause.swap(false, Ordering::SeqCst) {
            stage("meta.paused");
            s.barrier.wait();
            s.barrier.wait();
        }
    }
}
pub(crate) fn setup_enter() {
    if let Some(s) = SHADOW.get() {
        stage("setup.enter");
        if s.case == ShadowCase::Settings {
            s.barrier.wait();
        }
    }
}
pub(crate) fn before_observation() {
    if let Some(s) = SHADOW.get() {
        assert!(!HELD.get());
        stage("observe.enter");
        if s.case == ShadowCase::HideRegistered && FAULT.fetch_add(1, Ordering::SeqCst) == 40 {
            stage("launch.final");
            s.pause.store(true, Ordering::SeqCst);
        }
        if s.case == ShadowCase::Revoke {
            s.barrier.wait();
            s.barrier.wait();
        }
    }
}
pub(crate) fn watermark_prepared() {
    let Some(s) = SHADOW.get().filter(|s| s.case == ShadowCase::Watermark) else {
        return;
    };
    if transport::LAUNCH_GATE.try_lock().is_err() {
        stage("watermark.gate.held");
        std::process::exit(91);
    }
    stage("watermark.gate.free");
    let path = s
        .home
        .join(".gemini/antigravity-cli/brain/window-a")
        .join(transcript::LOG);
    let replacement = path.with_extension("replacement");
    fs::copy(&path, &replacement).unwrap();
    fs::rename(replacement, path).unwrap();
    stage("watermark.replaced");
}

pub(crate) fn before_registration() {
    if let Some(s) = SHADOW
        .get()
        .filter(|s| matches!(s.case, ShadowCase::HideRegister | ShadowCase::GrantRegister))
    {
        assert!(DB.try_lock().is_ok() && transport::LAUNCH_GATE.try_lock().is_ok());
        stage("register.paused");
        s.barrier.wait();
        s.barrier.wait();
    }
    if SHADOW.get().is_some_and(|s| s.case == ShadowCase::Post) {
        stage("registration.boundary");
        let c = DB.lock().unwrap();
        assert!(ledger::control_ready(&c, true).unwrap());
        assert_eq!(
            c.query_row("SELECT count(*) FROM agy_actions", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        // 只测到登记前。此子进程不创建客户端、不修改业务判定。
        stage("completed");
        std::process::exit(0);
    }
}

pub fn run_shadow_case(case: ShadowCase) {
    assert!(!cfg!(test));
    let home = dirs::home_dir().unwrap();
    let root = home.parent().unwrap();
    assert!(root
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("agy-r6-"));
    assert!(root.parent() == Some(env::temp_dir().canonicalize().unwrap().as_path()));
    assert!(home == root.join("home") && home.canonicalize().unwrap() == home);
    assert!(home == app_data_home() && home == env::current_dir().unwrap());
    for k in ["HOME", "TUVIS_HOME", "CFFIXED_USER_HOME", "USERPROFILE"] {
        assert!(PathBuf::from(env::var_os(k).unwrap()) == home);
    }
    assert!(hook_listener::default_events_dir() == home.join(".tuvis/events"));
    let restarting = case == ShadowCase::Flow && env::var_os("R6_RESTART").is_some();
    assert_eq!(home.join(".tuvis").try_exists().unwrap(), restarting);
    if restarting {
        assert!(matches!(
            env::var("R6_CLIENT_CASE").as_deref(),
            Ok("before" | "launching" | "running" | "decline")
        ));
        assert!(home.join("application.pid").is_file());
        assert!(home.join(".tuvis/tuvis.db").is_file());
    }
    let image = env::current_exe().unwrap();
    assert!(image == home.join(".local/bin/agy") && image.canonicalize().unwrap() == image);
    let bundled = image.with_file_name("tuvis-hook-listener");
    assert!(bundled.is_file() && bundled.canonicalize().unwrap() == bundled);
    let addr: SocketAddr = env::var("R6_PEER").unwrap().parse().unwrap();
    assert!(addr.ip().is_loopback() && addr.port() > 0);
    let service = env::var("R6_SERVICE").unwrap().parse().unwrap();
    let me = view::process(std::process::id()).unwrap();
    let peer = view::process(service).unwrap();
    let service_image = if matches!(
        case,
        ShadowCase::Peer2 | ShadowCase::ExplicitServer | ShadowCase::AgentView
    ) {
        image.with_file_name("agy.1700000000000000000.old")
    } else {
        image.clone()
    };
    assert!(me.exe == image && peer.exe == service_image && me.pid != service);
    let _socket = (!g1::unconnected())
        .then(|| TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap());
    let windows = env::var("R6_WINDOWS").unwrap().parse().unwrap();
    assert!(windows <= 2);
    assert!(SHADOW
        .set(Shadow {
            case,
            home: home.clone(),
            pid: me.pid,
            born: me.born,
            service,
            addr,
            windows: AtomicUsize::new(windows),
            barrier: Barrier::new(2),
            pause: AtomicBool::new(false)
        })
        .is_ok());
    if matches!(client::mode().as_str(), "disconnect" | "gate-disconnect") {
        client::SOCKET
            .set(_socket.as_ref().unwrap().try_clone().unwrap())
            .unwrap();
    }
    assert!(ledger::start_global(&DB).unwrap());
    {
        let c = DB.lock().unwrap();
        assert!(c.path().map(Path::new) == Some(home.join(".tuvis/tuvis.db").as_path()));
        assert!(ledger::control_ready(&c, true).unwrap());
        assert_eq!(pairing::device_count(&c), usize::from(restarting));
        agent_tool::set_tool_enabled_conn(&c, "antigravity", true);
        settings::try_set_setting_conn(&c, super::KEY_HOST_NAME, "shadow").unwrap();
        setup::write_takeover_enabled(&c, true).unwrap();
    }
    stage("global.ready");
    if case == ShadowCase::Watchdog {
        stage("ready");
        std::thread::sleep(Duration::from_secs(20));
        return;
    }
    let helper = setup::installed_helper_for_home(&home);
    assert!(helper.starts_with(home.join(".tuvis/bin")));
    fs::create_dir_all(helper.parent().unwrap()).unwrap();
    if !restarting {
        fs::copy(bundled, &helper).unwrap();
    }
    let file = statusline::statusline_config_path(&home);
    fs::create_dir_all(file.parent().unwrap()).unwrap();

    if case == ShadowCase::ImplicitAgent {
        fs::write(&file, r#"{"agentViewOnStart":true}"#).unwrap();
    }
    if !restarting {
        let cli = quota::VerifiedCli::pin(image).unwrap();
        let rev = config::access(None).unwrap().revision;
        assert!(
            config::access(Some((
                &rev,
                if matches!(case, ShadowCase::ExplicitServer | ShadowCase::Attach) {
                    "attach"
                } else {
                    "auto-start"
                },
                Some(&cli)
            )))
            .unwrap()
            .owned
        );
        let installed = setup::configure_in_with_intent(
            &home,
            &helper,
            false,
            |_, _| Err("unexpected"),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(installed.statusline, "managed");
        assert_eq!(installed.statusline_snapshot, "saved");
    }
    antigravity_remote::local_preflight(&home).unwrap();
    let dir = hook_listener::default_events_dir();
    let epoch = setup::collect_setup_facts(&home)
        .unwrap()
        .install_epoch
        .unwrap();
    assert_ne!(epoch, 0);
    stage("helper.present");
    publish_frame("window-a", "idle");
    let path = dir.join(view::view_slot(me.pid, me.born).unwrap());
    let slot = view::read(&path).unwrap();
    assert_eq!(slot["configEpoch"].as_u64(), Some(epoch));
    let order = slot["order"].as_u64().unwrap();
    let transcript = file
        .parent()
        .unwrap()
        .join("brain/window-a")
        .join(transcript::LOG);
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let row = if case == ShadowCase::Peer2 {
        json!({"step_index":0,"type":"USER_INPUT","status":"DONE","content":"probe"})
    } else {
        formal_input(0, order)
    };
    let text = if matches!(case, ShadowCase::AgentView | ShadowCase::ExplicitServer) {
        let reply = json!({"type":"PLANNER_RESPONSE","status":"DONE","step_index":1,"created_at":row["created_at"],"content":"ok"});
        format!("{row}\n{reply}\n")
    } else {
        format!("{row}\n")
    };
    if !restarting {
        fs::write(transcript, text).unwrap();
    }
    let start = Instant::now();
    while let Err(reason) = statusline::diagnose_live_view(&dir, me.pid, view::seconds(me.born)) {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "window {reason:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    stage("window.ready");
    if case == ShadowCase::LongQuiet {
        stage("ready");
        verify_quiet_board(order);
        return;
    }
    if matches!(
        case,
        ShadowCase::Peer1
            | ShadowCase::Peer2
            | ShadowCase::Peer3
            | ShadowCase::Peer4
            | ShadowCase::Peer5
            | ShadowCase::Peer6
            | ShadowCase::Peer7
            | ShadowCase::Peer8
            | ShadowCase::Peer9
    ) {
        stage("ready");
        tauri::async_runtime::block_on(Box::pin(peer_case(case)));
        return;
    }
    // 保持与正常监听相同的任务身份、槽位检查和监听登记。只装配 Router，不开放 HTTP 端口。
    let (start, wait) = tokio::sync::oneshot::channel();
    let (done, finished) = std::sync::mpsc::sync_channel(1);
    let task = tauri::async_runtime::spawn(async move {
        wait.await.unwrap();
        exercise().await;
        done.send(()).unwrap();
    });
    let handle = super::ServerHandle {
        task,
        tunnel_owner: 0,
    };
    assert!(super::SERVER_HANDLE
        .lock()
        .unwrap()
        .replace(handle)
        .is_none());
    start.send(()).unwrap();
    finished.recv().unwrap();
    let task = super::SERVER_HANDLE
        .lock()
        .unwrap()
        .take()
        .unwrap()
        .into_task();
    tauri::async_runtime::block_on(task).unwrap();
}

async fn request(
    app: &Router,
    path: &str,
    cookie: &str,
    body: Option<Value>,
) -> axum::response::Response {
    traced_request(app, path, cookie, body, None).await
}
async fn traced_request(
    app: &Router,
    path: &str,
    cookie: &str,
    body: Option<Value>,
    trace: Option<&str>,
) -> axum::response::Response {
    let mut req = Request::builder()
        .method(if body.is_none() { "GET" } else { "POST" })
        .uri(format!("/m/api/v1/{path}"))
        .header("content-type", "application/json")
        .extension(ConnectInfo(
            "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
        ));
    if let Some(trace) = trace {
        req = req.header("X-Tuvis-Trace", trace);
    }
    if !cookie.is_empty() {
        req = req.header("cookie", cookie);
    }
    app.clone()
        .oneshot(
            req.body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap()
}
async fn get(app: &Router, path: &str, cookie: &str) -> Value {
    let r = request(app, path, cookie, None).await;
    assert_eq!(r.status(), 200);
    serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 65536).await.unwrap()).unwrap()
}

async fn exercise() {
    let s = shadow();
    let st = super::native_state();
    assert!(matches!(st.store, pairing::DeviceStore::Global));
    let listener = Listener::new(true);
    let _worker = listener.start_bound(st.clone()).await.unwrap().unwrap();
    let app = server::static_with_runtime(st.clone(), listener.0.clone());
    if browser::active() {
        return Box::pin(browser::exercise(app)).await;
    }
    if s.case == ShadowCase::Flow && env::var_os("R6_RESTART").is_some() {
        let sid = format!("agy:cli:{}:{}:window-a", view::seconds(s.born), s.pid);
        client::restored(&app, &sid).await;
        return;
    }
    let pin = pin::generate_pin();
    pin::set_pin(&pin);
    let r = request(&app, "pair/pin", "", Some(json!({"pin":pin}))).await;
    assert_eq!(r.status(), 200);
    let cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let device = cookie.strip_prefix("mam_device=").unwrap().to_owned();
    let host = commands::current_host_id().unwrap();
    let sid = format!("agy:cli:{}:{}:window-a", view::seconds(s.born), s.pid);
    commands::set_antigravity_dev_test(true, sid.clone(), Some(device.clone()), None)
        .await
        .unwrap();
    assert!(st.store.with(|c| pairing::device_valid(
        c,
        &device,
        chrono::Utc::now().timestamp_millis()
    )));
    assert!(st
        .store
        .with(|c| setup::dev_authorized(c, &ledger::device_key(&device), &host, &sid)));
    stage("paired.authorized");
    let view_path = format!("antigravity/view?expected_host_id={host}&session_id={sid}");
    if g1::exercise(&app, &view_path, &cookie, &sid, &host, &st.store).await {
        return;
    }
    if s.case == ShadowCase::Settings {
        stage("ready");
        let status = std::thread::spawn(move || {
            s.barrier.wait();
            stage("status.enter");
            assert!(super::remote_status()["enabled"].is_boolean());
            stage("status.return");
        });
        let result = commands::read_antigravity_cli_setup(None).await.unwrap();
        assert_eq!(result.listener, "present");
        assert_eq!(result.service_state.as_deref(), Some("program_stale"));
        stage("setup.return");
        status.join().unwrap();
        return;
    }
    if s.case == ShadowCase::BusySetup {
        stage("ready");
        s.pause.store(true, Ordering::SeqCst);
        let mut first = tokio::spawn(commands::read_antigravity_cli_setup(None));
        tokio::task::spawn_blocking(|| shadow().barrier.wait())
            .await
            .unwrap();
        // 调用者丢失等待权不能放开真实工作。分别模拟多轮超时重查和真实撤权后的重查。
        assert!(tokio::time::timeout(Duration::from_millis(25), &mut first)
            .await
            .is_err());
        stage("caller.timed.out");
        drop(first);
        let mut busy = 0;
        for attempt in 0..5 {
            if attempt == 3 {
                commands::clear_dev_test_authorization().unwrap();
                stage("write.done");
            }
            let result = if attempt == 4 {
                commands::recheck_antigravity_service().await.map(|_| ())
            } else {
                commands::read_antigravity_cli_setup(None).await.map(|_| ())
            };
            if matches!(result,Err(ref code) if code == "probe_busy") {
                busy += 1;
            }
        }
        assert!(!commands::read_antigravity_dev_test().await.unwrap().enabled);
        stage("independent.read");
        tokio::task::spawn_blocking(|| shadow().barrier.wait())
            .await
            .unwrap();
        assert_eq!(PEAK_PROBES.load(Ordering::SeqCst), 1);
        assert_eq!(busy, 5);
        assert_eq!(TOTAL_PROBES.load(Ordering::SeqCst), 1);
        stage("retries.bounded");
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match commands::read_antigravity_cli_setup(None).await {
                Ok(result) => {
                    assert_eq!(result.send, "unavailable");
                    break;
                }
                Err(e) if e == "probe_busy" && Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                _ => panic!("probe did not recover"),
            }
        }
        assert_eq!(PEAK_PROBES.load(Ordering::SeqCst), 1);
        assert_eq!(TOTAL_PROBES.load(Ordering::SeqCst), 2);
        stage("probe.recovered");
        return;
    }
    if s.case == ShadowCase::SlowSetup {
        stage("ready");
        for mutation in ["grant", "intent", "revision"] {
            s.pause.store(true, Ordering::SeqCst);
            let pending = tokio::spawn(commands::read_antigravity_cli_setup(None));
            tokio::task::spawn_blocking(|| shadow().barrier.wait())
                .await
                .unwrap();
            match mutation {
                "grant" => commands::clear_dev_test_authorization().unwrap(),
                "intent" => {
                    setup::disable_takeover_and_revoke_grant_tx(&DB.lock().unwrap()).unwrap()
                }
                _ => {
                    let path = statusline::statusline_config_path(&s.home);
                    let mut bytes = fs::read(&path).unwrap();
                    bytes.push(b' ');
                    fs::write(&path, bytes).unwrap();
                }
            }
            stage(mutation);
            tokio::task::spawn_blocking(|| shadow().barrier.wait())
                .await
                .unwrap();
            assert!(
                matches!(pending.await.unwrap(), Err(e) if e == "config_stale"),
                "stale probe result survived {mutation}"
            );
            stage("stale.discarded");
        }
        return;
    }
    if s.case == ShadowCase::Link {
        let url = "https://antigravity.google.com/r/shadow";
        commands::change_antigravity_target(17, 100, Some(url.into()))
            .await
            .unwrap();
        stage("link.saved");
        let path = format!("antigravity/official?expected_host_id={host}");
        let mut active = (listener, _worker, app);
        for windows in [0, 1, 2] {
            s.windows.store(windows, Ordering::SeqCst);
            if windows != 0 {
                let (old, worker, router) = active;
                drop(router);
                let old_epoch = old.0.epoch;
                drop(old);
                worker.await.unwrap();
                assert!(ledger::start_global(&DB).unwrap());
                let new = Listener::new(true);
                assert_ne!(new.0.epoch, old_epoch);
                let worker = new.start_bound(st.clone()).await.unwrap().unwrap();
                let router = server::static_with_runtime(st.clone(), new.0.clone());
                active = (new, worker, router);
                assert!(st.store.with(|c| ledger::control_ready(c, true).unwrap()
                    && pairing::device_valid(c, &device, chrono::Utc::now().timestamp_millis())));
                assert_eq!(commands::current_host_id().unwrap(), host);
                stage("listener.restarted");
            }
            let app = &active.2;
            stage("ready");
            s.pause.store(true, Ordering::SeqCst);
            let setup = tokio::spawn(commands::read_antigravity_cli_setup(None));
            tokio::task::spawn_blocking(|| shadow().barrier.wait())
                .await
                .unwrap();
            assert_eq!(get(app, &path, &cookie).await["officialUrl"], url);
            assert!(get(app, "host", &cookie).await["host"]["hostId"] == host);
            assert_eq!(
                request(
                    app,
                    "antigravity/official?expected_host_id=foreign",
                    &cookie,
                    None
                )
                .await
                .status(),
                409
            );
            assert_eq!(request(app, &path, "", None).await.status(), 403);
            assert_eq!(get(app, &path, &cookie).await["officialUrl"], url);
            stage("link.independent");
            if windows == 2 {
                commands::change_antigravity_target(0, 0, None)
                    .await
                    .unwrap();
                assert!(get(app, &path, &cookie).await.get("officialUrl").is_none());
                stage("link.removed");
            }
            tokio::task::spawn_blocking(|| shadow().barrier.wait())
                .await
                .unwrap();
            setup.await.unwrap().unwrap();
        }
        return;
    }
    let twins = matches!(
        s.case,
        ShadowCase::TwoRoots
            | ShadowCase::PartialScan
            | ShadowCase::OtherWindow
            | ShadowCase::DeliveryBirth
    )
    .then(|| {
        let mut b = Twin::join(false);
        WINDOW_B.set((b.child.id(), b.born)).unwrap();
        b.publish("window-b");
        let mut d = Twin::join(true);
        let (_, guard) = crate::adapter::antigravity::launch::spawn_delivery(|| {
            Ok::<_, ()>(((), d.child.id(), Some(d.born)))
        })
        .unwrap();
        assert!(crate::adapter::antigravity::launch::is_delivery(
            d.child.id(),
            view::seconds(d.born)
        ));
        assert!(!crate::adapter::antigravity::launch::is_exact_delivery(
            d.child.id(),
            d.born ^ 1
        ));
        d.publish("window-a");
        assert!(statusline::live_view(
            &hook_listener::default_events_dir(),
            d.child.id(),
            view::seconds(d.born)
        )
        .is_none());
        (b, d, guard)
    });
    let view = get(&app, &view_path, &cookie).await;
    if matches!(
        s.case,
        ShadowCase::Auto
            | ShadowCase::Attach
            | ShadowCase::Server
            | ShadowCase::Agent
            | ShadowCase::ServerAgent
            | ShadowCase::ImplicitAgent
            | ShadowCase::Independent
    ) {
        stage("ready");
        let messages=format!("session-messages/guarded?agent_type=antigravity&expected_host_id={host}&session_id={sid}");
        assert_eq!(
            get(&app, &messages, &cookie).await["antigravity"]["readLevel"],
            "verified_record"
        );
        let ok = matches!(
            s.case,
            ShadowCase::Auto | ShadowCase::Attach | ShadowCase::Server
        );
        assert_eq!(view["allowed"] == json!(["send"]), ok, "wrong launch grant");
        assert_eq!(view["binding"].is_string(), ok);
        if ok {
            let rt = listener.0.clone();
            let token = view["binding"].as_str().unwrap().to_owned();
            tokio::task::spawn_blocking(move || {
                dispatch::verify_shadow_launch(&st, &rt, &device, &sid, &token)
            })
            .await
            .unwrap()
            .unwrap();
            stage("launch.verified");
        } else {
            let body = json!({"expectedHostId":host,"sessionId":sid,"binding":"s-fake","actionId":"fake","kind":"send","text":"probe","objectIds":[]});
            assert_eq!(
                request(&app, "antigravity/actions", &cookie, Some(body))
                    .await
                    .status(),
                409
            );
            assert_eq!(
                st.store
                    .with(
                        |c| c.query_row("SELECT COUNT(*) FROM agy_actions", [], |r| r
                            .get::<_, i64>(0))
                    )
                    .unwrap(),
                0
            );
            stage("readonly.no_effect");
        }
        return;
    }
    if matches!(
        s.case,
        ShadowCase::AgentView | ShadowCase::ExplicitServer | ShadowCase::Override
    ) {
        stage("ready");
        let messages = format!(
            "session-messages?agent_type=antigravity&expected_host_id={host}&session_id={sid}"
        );
        let read = get(&app, &messages, &cookie).await;
        assert_eq!(read["antigravity"]["readLevel"], "verified_record");
        assert!(!read["messages"].as_array().unwrap().is_empty());
        let expect = s.case == ShadowCase::ExplicitServer;
        assert_eq!(
            view["sendState"] == "ready",
            expect,
            "launch classification lost: {:?}",
            view["reason"]
        );
        assert_eq!(view["binding"].is_string(), expect);
        return;
    }
    assert!(
        view["allowed"]
            .as_array()
            .is_some_and(|ops| ops.iter().any(|v| v == "send")),
        "view {:?} {:?}",
        view["sendState"],
        view["reason"]
    );
    let token = view["binding"].as_str().unwrap().to_owned();
    stage("ticket.issued");
    stage("ready");
    match s.case {
        ShadowCase::TwoRoots
        | ShadowCase::PartialScan
        | ShadowCase::OtherWindow
        | ShadowCase::DeliveryBirth => {
            let (mut b, d, guard) = twins.unwrap();
            if s.case == ShadowCase::DeliveryBirth {
                drop(guard);
                let _seconds_only = crate::adapter::antigravity::launch::register_delivery(
                    d.child.id(),
                    view::seconds(d.born),
                );
                assert_ne!(
                    get(&app, &view_path, &cookie).await["sendState"],
                    "ready",
                    "second-granularity registration excluded a live client"
                );
                return;
            }
            let dir = hook_listener::default_events_dir();
            let frame = statusline::live_view(&dir, b.child.id(), view::seconds(b.born)).unwrap();
            assert_eq!(frame.frame.conversation_id, "window-b");
            assert_eq!(
                crate::services::antigravity_control::peer::resolve(&frame, &s.home)
                    .await
                    .unwrap()
                    .root,
                "window-b"
            );
            if matches!(s.case, ShadowCase::TwoRoots | ShadowCase::OtherWindow) {
                let path = s
                    .home
                    .join(".gemini/antigravity-cli/brain/window-b")
                    .join(transcript::LOG);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                let mut row = formal_input(0, frame.order);
                row["conversation_id"] = json!("window-b");
                fs::write(&path, format!("{row}\n")).unwrap();
                let b_sid = format!(
                    "agy:cli:{}:{}:window-b",
                    view::seconds(b.born),
                    b.child.id()
                );
                commands::set_antigravity_dev_test(true, b_sid.clone(), Some(device.clone()), None)
                    .await
                    .unwrap();
                let second = get(
                    &app,
                    &format!("antigravity/view?expected_host_id={host}&session_id={b_sid}"),
                    &cookie,
                )
                .await;
                assert_eq!(second["sendState"], "ready");
                assert_ne!(second["viewId"], view["viewId"]);
                if s.case == ShadowCase::OtherWindow {
                    let path = dir.join(view::view_slot(s.pid, s.born).unwrap());
                    let b_url =
                        format!("antigravity/view?expected_host_id={host}&session_id={b_sid}");
                    let mut stale = view::read(&path).unwrap();
                    stale["sourceOrder"] = json!(s.born);
                    fs::write(&path, stale.to_string()).unwrap();
                    let blocked = get(&app, &b_url, &cookie).await;
                    assert_eq!(blocked["reason"], "scan_incomplete");
                    assert!(blocked["binding"].is_null());
                    assert_eq!(blocked["turn"], second["turn"]);
                    assert!(
                        blocked["viewId"] == second["viewId"],
                        "another client's stale frame changed B's identity"
                    );
                    let messages=format!("session-messages?agent_type=antigravity&expected_host_id={host}&session_id={b_sid}");
                    let read = get(&app, &messages, &cookie).await;
                    assert_eq!(read["antigravity"]["readLevel"], "verified_record");
                    publish_frame("window-a", "idle");
                    let issued = get(&app, &b_url, &cookie).await;
                    assert_eq!(issued["sendState"], "ready");
                    let ticket = issued["binding"].as_str().unwrap().to_owned();
                    publish_frame("window-b", "idle");
                    let state = st.clone();
                    let dev = device.clone();
                    let target = b_sid.clone();
                    let rt = listener.0.clone();
                    assert!(
                        tokio::task::spawn_blocking(move || dispatch::verify_shadow_launch(
                            &state, &rt, &dev, &target, &ticket
                        ))
                        .await
                        .unwrap()
                        .is_err()
                    );
                    assert_eq!(
                        get(&app, &b_url, &cookie).await["reason"],
                        "multiple_owners"
                    );
                    assert!(get(&app, &view_path, &cookie).await["binding"].is_null());
                    assert_eq!(
                        st.store
                            .with(
                                |c| c.query_row("SELECT count(*) FROM agy_actions", [], |r| r
                                    .get::<_, i64>(0))
                            )
                            .unwrap(),
                        0
                    );
                    stage("other.recovered");
                    return;
                }
                commands::set_antigravity_dev_test(true, sid.clone(), Some(device.clone()), None)
                    .await
                    .unwrap();
                stage("second.ready");
            }
            stage("distinct.ready");
            b.publish("window-a");
            let path = dir.join(view::view_slot(b.child.id(), b.born).unwrap());
            if s.case == ShadowCase::PartialScan {
                fs::File::open(&path)
                    .unwrap()
                    .set_modified(std::time::SystemTime::now() - Duration::from_secs(90_000))
                    .unwrap();
                for i in 0..4100 {
                    fs::write(dir.join(format!("noise-{i}")), []).unwrap();
                }
            }
            let conflict = get(&app, &view_path, &cookie).await;
            assert_ne!(
                conflict["sendState"], "ready",
                "duplicate live owner escaped"
            );
            assert_eq!(conflict["reason"], "multiple_owners");
            assert!(conflict["binding"].is_null());
            stage("duplicate.blocked");
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            let missing = get(&app, &view_path, &cookie).await;
            assert_ne!(missing["sendState"], "ready", "unreadable owner escaped");
            assert_eq!(missing["reason"], "root_changed");
            stage("missing.blocked");
            fs::remove_dir(&path).unwrap();
            b.publish("window-b");
            assert_eq!(get(&app, &view_path, &cookie).await["sendState"], "ready");
            if s.case == ShadowCase::PartialScan {
                let original = view::read(&path).unwrap();
                for key in ["sourceOrder", "configRootIdentity", "configEpoch"] {
                    let mut stale = original.clone();
                    stale.as_object_mut().unwrap().remove(key);
                    fs::write(&path, stale.to_string()).unwrap();
                    assert_ne!(
                        get(&app, &view_path, &cookie).await["sendState"],
                        "ready",
                        "unverified peer slot: {key}"
                    );
                    assert!(
                        statusline::live_view(&dir, b.child.id(), view::seconds(b.born)).is_some()
                    );
                }
                fs::write(&path, original.to_string()).unwrap();
                assert_eq!(get(&app, &view_path, &cookie).await["sendState"], "ready");
                stage("unconfirmed.peer.blocked");
                let ready = get(&app, &view_path, &cookie).await;
                dispatch::shadow_pending(
                    &st,
                    &listener.0,
                    &sid,
                    ready["binding"].as_str().unwrap(),
                );
                fs::remove_file(&path).unwrap();
                let file = s
                    .home
                    .join(".gemini/antigravity-cli/brain/window-a")
                    .join(transcript::LOG);
                let mut writer = fs::OpenOptions::new().append(true).open(file).unwrap();
                use std::io::Write;
                writeln!(
                    writer,
                    "{}",
                    formal_input(1, chrono::Utc::now().timestamp_micros() as u64)
                )
                .unwrap();
                drop(writer);
                publish_frame("window-a", "idle");
                let unavailable = get(&app, &view_path, &cookie).await;
                assert!(unavailable["binding"].is_null());
                let result=get(&app,&format!("antigravity/receipt?expected_host_id={host}&session_id={sid}&action_id=prior"),&cookie).await;
                assert_eq!(
                    result["state"], "observed",
                    "unavailable peer blocked an existing receipt"
                );
                assert_eq!(unavailable["viewId"], ready["viewId"]);
                stage("pending.observed");
            }
        }
        ShadowCase::TurnOrder => {
            check_late_summary();
            let dir = hook_listener::default_events_dir();
            let slot = dir.join(view::view_slot(s.pid, s.born).unwrap());
            let frame = view::read(&slot).unwrap();
            let file = s
                .home
                .join(".gemini/antigravity-cli/brain/window-a")
                .join(transcript::LOG);
            let first = fs::read_to_string(&file).unwrap();
            let next = formal_input(1, frame["order"].as_u64().unwrap() + 1);
            fs::write(&file, format!("{first}{next}\n")).unwrap();
            assert_ne!(
                get(&app, &view_path, &cookie).await["sendState"],
                "ready",
                "old frame authorized new input"
            );
            for bad in [
                format!("{first}{{"),
                format!("{first}bad\n"),
                format!(
                    "{first}{}\n",
                    json!({"step_index":2,"type":"RUN_COMMAND","status":"PENDING_APPROVAL"})
                ),
            ] {
                fs::write(&file, bad).unwrap();
                assert_ne!(
                    get(&app, &view_path, &cookie).await["sendState"],
                    "ready",
                    "invalid or pending record authorized"
                );
            }
            fs::write(&file, first).unwrap();
            publish_frame("window-a", "working");
            assert_ne!(
                get(&app, &view_path, &cookie).await["sendState"],
                "ready",
                "busy frame authorized"
            );
            publish_frame("window-a", "idle");
            assert_eq!(get(&app, &view_path, &cookie).await["sendState"], "ready");
            let messages = format!(
                "session-messages?agent_type=antigravity&expected_host_id={host}&session_id={sid}"
            );
            let observed = get(&app, &messages, &cookie).await;
            assert_eq!(observed["antigravity"]["readLevel"], "verified_record");
            assert!(!observed["messages"].as_array().unwrap().is_empty());
            let mut wrong = frame.clone();
            wrong["configRootIdentity"] = json!("other");
            fs::write(&slot, wrong.to_string()).unwrap();
            assert_eq!(
                get(&app, &view_path, &cookie).await["reason"],
                "root_changed"
            );
            let mut other = frame.clone();
            let born = s.born ^ 1;
            assert_eq!(view::seconds(born), view::seconds(s.born));
            other["born"] = json!(born);
            fs::write(&slot, other.to_string()).unwrap();
            assert!(statusline::live_view(&dir, s.pid, view::seconds(s.born)).is_none());
            for epoch in [
                None,
                Some(0),
                Some(frame["configEpoch"].as_u64().unwrap() ^ 2),
            ] {
                let mut old = frame.clone();
                if let Some(e) = epoch {
                    old["configEpoch"] = json!(e)
                } else {
                    old.as_object_mut().unwrap().remove("configEpoch");
                }
                fs::write(&slot, old.to_string()).unwrap();
                assert!(statusline::live_view(&dir, s.pid, view::seconds(s.born)).is_some());
                assert_ne!(
                    get(&app, &view_path, &cookie).await["sendState"],
                    "ready",
                    "old installation authorized"
                );
            }
            assert_eq!(
                get(&app, &messages, &cookie).await["messages"],
                observed["messages"]
            );
            let helper = setup::installed_helper_for_home(&s.home);
            setup::reconcile_install(&s.home, &helper, setup::InstallCause::Configure).unwrap();
            publish_frame("window-a", "idle");
            assert_ne!(
                view::read(&slot).unwrap()["configEpoch"],
                frame["configEpoch"]
            );
            let rt = listener.0.clone();
            let session = sid.clone();
            let device_clone = device.clone();
            let old = token.clone();
            let state = st.clone();
            assert!(
                tokio::task::spawn_blocking(move || dispatch::verify_shadow_launch(
                    &state,
                    &rt,
                    &device_clone,
                    &session,
                    &old
                ))
                .await
                .unwrap()
                .is_err(),
                "new install revived old ticket"
            );
            let body = json!({"expectedHostId":host,"sessionId":sid,"binding":token,"actionId":"shadow-probe","kind":"send","text":"probe","objectIds":[]});
            let result = request(&app, "antigravity/actions", &cookie, Some(body)).await;
            assert_ne!(result.status(), 200, "old ticket reached dispatch");
            assert_eq!(
                st.store
                    .with(|c| c.query_row(
                        "SELECT phase FROM agy_actions WHERE action='shadow-probe'",
                        [],
                        |r| r.get::<_, String>(0)
                    ))
                    .unwrap(),
                "notSent"
            );
            assert_eq!(get(&app, &view_path, &cookie).await["sendState"], "ready");
            publish_frame("window-b", "idle");
            assert_ne!(
                get(&app, &view_path, &cookie).await["sendState"],
                "ready",
                "root changed"
            );
        }
        ShadowCase::NineStates => {
            let check = |page: &Value, state: &str, reason: &str| {
                assert_eq!(page["sendState"], state);
                let op = &page["operationStatus"]["send"];
                assert_eq!(op["reasonCode"], reason, "send decision for {state}");
                assert_eq!(op["availability"] == "ready", state == "ready");
                assert_eq!(
                    page["allowed"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|x| x == "send"),
                    state == "ready"
                );
                assert!(op["generationRef"].is_string());
                println!("R6|state.{state}.{reason}");
            };
            check(&view, "ready", "ready");
            let draft = view["draftScope"].as_str().unwrap().to_owned();
            assert_eq!(draft.len(), 64);
            let messages=format!("session-messages/guarded?agent_type=antigravity&expected_host_id={host}&session_id={sid}");
            let page = get(&app, &messages, &cookie).await;
            assert_eq!(page["antigravity"]["draftScope"], draft);
            assert_ne!(
                page["antigravity"]["operationStatus"]["send"]["availability"],
                "ready"
            );
            assert!(page["antigravity"]["control"]["binding"].is_null());
            FAULT.store(30, Ordering::SeqCst);
            let page = get(&app, &messages, &cookie).await;
            assert_eq!(
                page["antigravity"]["operationStatus"]["send"]["reasonCode"],
                "turn_unknown"
            );
            assert_eq!(page["antigravity"]["draftScope"], draft);
            check(
                &get(&app, &view_path, &cookie).await,
                "window_unverified",
                "turn_unknown",
            );
            FAULT.store(32, Ordering::SeqCst);
            assert_eq!(request(&app, &view_path, &cookie, None).await.status(), 503);
            FAULT.store(31, Ordering::SeqCst);
            let cfg = statusline::statusline_config_path(&s.home);
            let original = fs::read(&cfg).unwrap();
            fs::write(&cfg, b"{}").unwrap();
            check(
                &get(&app, &view_path, &cookie).await,
                "config_incomplete",
                "config_incomplete",
            );
            setup::write_takeover_enabled(&DB.lock().unwrap(), false).unwrap();
            check(
                &get(&app, &view_path, &cookie).await,
                "takeover_disabled",
                "takeover_disabled",
            );
            setup::write_takeover_enabled(&DB.lock().unwrap(), true).unwrap();
            fs::write(&cfg, original).unwrap();
            FAULT.store(0, Ordering::SeqCst);
            publish_frame("window-a", "working");
            let busy = get(&app, &view_path, &cookie).await;
            check(&busy, "window_busy", "window_busy");
            assert_eq!(busy["draftScope"], draft);
            commands::set_antigravity_dev_test(false, String::new(), None, None)
                .await
                .unwrap();
            check(
                &get(&app, &view_path, &cookie).await,
                "device_unauthorized",
                "dev_test_required",
            );
            publish_frame("window-a", "idle");
            commands::set_antigravity_dev_test(true, sid.clone(), Some(device.clone()), None)
                .await
                .unwrap();
            let ready = get(&app, &view_path, &cookie).await;
            check(&ready, "ready", "ready");
            assert_eq!(ready["draftScope"], draft);
            dispatch::shadow_pending(&st, &listener.0, &sid, ready["binding"].as_str().unwrap());
            publish_frame("window-a", "working");
            check(
                &get(&app, &view_path, &cookie).await,
                "action_pending",
                "action_pending",
            );
            st.store.revoke_device_gated(&device).unwrap();
            let denied = request(&app, &view_path, &cookie, None).await;
            assert_eq!(denied.status(), 403);
            assert!(axum::body::to_bytes(denied.into_body(), 1024)
                .await
                .unwrap()
                .is_empty());
            stage("state.unpaired");
        }
        ShadowCase::SplitOps => {
            assert_eq!(view["allowed"], json!(["send"]));
            for key in [
                "approve",
                "reject",
                "answer",
                "mode",
                "acceptPlan",
                "returnPlan",
                "stop",
                "steer",
                "queue",
                "manageQueue",
                "attach",
            ] {
                assert_eq!(
                    view["operationStatus"][key]["reasonCode"], "provider_missing",
                    "{key} borrowed send"
                );
            }
            for kind in ["approve", "reject"] {
                let body = json!({"expectedHostId":host,"sessionId":sid,"binding":token,"actionId":kind,"kind":kind,"turn":view["turn"],"id":"pending","revision":"v1"});
                let r = request(&app, "antigravity/actions", &cookie, Some(body)).await;
                assert_eq!(r.status(), 403);
                let error: Value = serde_json::from_slice(
                    &axum::body::to_bytes(r.into_body(), 1024).await.unwrap(),
                )
                .unwrap();
                assert_eq!(error["error"], "antigravity_read_only");
            }
            assert_eq!(
                st.store
                    .with(
                        |c| c.query_row("SELECT COUNT(*) FROM agy_actions", [], |r| r
                            .get::<_, i64>(0))
                    )
                    .unwrap(),
                0
            );
            stage("send.only");
            let slot =
                hook_listener::default_events_dir().join(view::view_slot(s.pid, s.born).unwrap());
            let original = view::read(&slot).unwrap();
            for (key, value, expected) in [
                ("configEpoch", json!(0), "install_unknown"),
                (
                    "configRootIdentity",
                    json!("other"),
                    "config_root_unverified",
                ),
            ] {
                let mut stale = original.clone();
                stale[key] = value;
                fs::write(&slot, stale.to_string()).unwrap();
                let page = get(&app, &view_path, &cookie).await;
                assert_eq!(page["operationStatus"]["send"]["reasonCode"], expected);
                assert_eq!(page["sendState"], "window_unverified");
                assert!(page["binding"].is_null());
            }
            fs::write(&slot, original.to_string()).unwrap();
            assert_eq!(
                get(&app, &view_path, &cookie).await["draftScope"],
                view["draftScope"]
            );
            fs::remove_file(&slot).unwrap();
            let messages=format!("session-messages/guarded?agent_type=antigravity&expected_host_id={host}&session_id={sid}");
            let page = get(&app, &messages, &cookie).await;
            let meta = &page["antigravity"];
            assert_eq!(meta["capabilities"]["read"], true);
            assert!(meta["control"].is_null() && meta["draftScope"].is_null());
            assert_eq!(
                meta["operationStatus"]["send"]["reasonCode"],
                "frame_invalid"
            );
            stage("record.only");
        }
        ShadowCase::DirectDenial => {
            let post = |binding: &str, action: &str| json!({"expectedHostId":host,"sessionId":sid,"binding":binding,"actionId":action,"kind":"send","text":"probe","objectIds":[]});
            let actions = "antigravity/actions";
            let count = || {
                st.store
                    .with(|c| {
                        c.query_row("SELECT COUNT(*) FROM agy_actions", [], |r| {
                            r.get::<_, i64>(0)
                        })
                    })
                    .unwrap()
            };
            let receipt = format!(
                "antigravity/receipt?expected_host_id={host}&session_id={sid}&action_id=expired"
            );
            assert_eq!(request(&app, &receipt, &cookie, None).await.status(), 404);
            for fake in ["s-forged", "q-forged"] {
                assert_eq!(
                    request(&app, actions, &cookie, Some(post(fake, "invalid")))
                        .await
                        .status(),
                    409
                );
            }
            let mut wrong = post(&token, "host");
            wrong["expectedHostId"] = json!("foreign");
            assert_eq!(
                request(&app, actions, &cookie, Some(wrong)).await.status(),
                409
            );
            assert_eq!(count(), 0);
            let second_pin = pin::generate_pin();
            pin::set_pin(&second_pin);
            let other = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/m/api/v1/pair/pin")
                        .header("content-type", "application/json")
                        .header("user-agent", "shadow-second")
                        .extension(ConnectInfo(
                            "127.0.0.1:12346".parse::<SocketAddr>().unwrap(),
                        ))
                        .body(Body::from(json!({"pin":second_pin}).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(other.status(), 200);
            let other = other.headers()["set-cookie"]
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            assert_ne!(other, cookie);
            let unauthorized = get(&app, &view_path, other).await;
            assert_eq!(unauthorized["sendState"], "device_unauthorized");
            assert!(unauthorized["binding"].is_null());
            assert_ne!(unauthorized["draftScope"], view["draftScope"]);
            assert_eq!(
                request(&app, actions, other, Some(post(&token, "stolen")))
                    .await
                    .status(),
                403
            );
            assert_eq!(count(), 0);
            stage("device.isolated");
            listener.0.expire_for_test(&token);
            let old = post(&token, "expired");
            assert_eq!(
                request(&app, actions, &cookie, Some(old.clone()))
                    .await
                    .status(),
                409
            );
            assert_eq!(get(&app, &receipt, &cookie).await["state"], "notSent");
            assert_eq!(
                request(&app, actions, &cookie, Some(old)).await.status(),
                200
            );
            assert_eq!(count(), 1);
            stage("expired.recorded.once");
            let issued = get(&app, &view_path, &cookie).await;
            let token = issued["binding"].as_str().unwrap();
            assert_eq!(crate::database::board_hidden_hide(&sid), 1);
            for (path, body) in [
                (&view_path[..], None),
                (actions, Some(post(token, "hidden"))),
            ] {
                let r = request(&app, path, &cookie, body).await;
                assert_eq!(r.status(), 403);
                let error: Value = serde_json::from_slice(
                    &axum::body::to_bytes(r.into_body(), 1024).await.unwrap(),
                )
                .unwrap();
                assert_eq!(error["reasonCode"], "target_hidden");
            }
            setup::write_takeover_enabled(&DB.lock().unwrap(), false).unwrap();
            let r = request(&app, &view_path, &cookie, None).await;
            assert_eq!(
                r.status(),
                403,
                "hidden card leaked a control projection while takeover was off"
            );
            assert_eq!(crate::database::board_hidden_unhide(&sid), 1);
            st.store.revoke_device_gated(&device).unwrap();
            let r = request(&app, actions, &cookie, Some(post(token, "revoked"))).await;
            assert_eq!(r.status(), 403);
            assert!(axum::body::to_bytes(r.into_body(), 1024)
                .await
                .unwrap()
                .is_empty());
            assert_eq!(count(), 1);
            stage("hidden.revoked.separate");
        }
        ShadowCase::ServiceErrors => {
            let alt: SocketAddr = fs::read_to_string(s.home.join("alternate"))
                .unwrap()
                .parse()
                .unwrap();
            assert!(alt.ip().is_loopback());
            let _alt = TcpStream::connect(alt).unwrap();
            for (n, reason) in [
                (3, "service_not_started"),
                (4, "service_starting"),
                (5, "auth_timeout"),
                (6, "auth_rejected"),
                (26, "auth_rejected"),
                (27, "auth_timeout"),
                (28, "service_changed"),
            ] {
                FAULT.store(n, Ordering::SeqCst);
                let page = get(&app, &view_path, &cookie).await;
                assert_eq!(
                    page["operationStatus"]["send"]["reasonCode"], reason,
                    "fault {n}"
                );
                assert!(page["binding"].is_null());
                println!("R6|blocked.{n}.{reason}");
            }
        }
        ShadowCase::BusyTurn | ShadowCase::BusyContract => {
            publish_frame("window-a", "working");
            let expected = if s.case == ShadowCase::BusyTurn {
                let file = s
                    .home
                    .join(".gemini/antigravity-cli/brain/window-a")
                    .join(transcript::LOG);
                let first = fs::read_to_string(&file).unwrap();
                fs::write(file, format!("{first}{{")).unwrap();
                "turn_unknown"
            } else {
                FAULT.store(10, Ordering::SeqCst);
                "contract_incompatible"
            };
            let page = get(&app, &view_path, &cookie).await;
            assert_eq!(page["operationStatus"]["send"]["reasonCode"], expected);
            assert_eq!(page["sendState"], "window_unverified");
        }
        ShadowCase::HideMeta
        | ShadowCase::HideRegister
        | ShadowCase::HideLaunch
        | ShadowCase::HideView
        | ShadowCase::HideRegistered
        | ShadowCase::GrantAba
        | ShadowCase::GrantView
        | ShadowCase::GrantRegister
        | ShadowCase::GrantLaunch => {
            let change = || async {
                if matches!(
                    s.case,
                    ShadowCase::GrantAba
                        | ShadowCase::GrantView
                        | ShadowCase::GrantRegister
                        | ShadowCase::GrantLaunch
                ) {
                    commands::set_antigravity_dev_test(true, String::new(), None, Some(true))
                        .await
                        .unwrap();
                    commands::set_antigravity_dev_test(
                        true,
                        sid.clone(),
                        Some(device.clone()),
                        None,
                    )
                    .await
                    .unwrap();
                    stage("grant.aba");
                } else {
                    assert_eq!(crate::database::board_hidden_hide(&sid), 1);
                    stage("hidden.now");
                }
            };
            let count = || {
                st.store
                    .with(|c| {
                        c.query_row("SELECT COUNT(*) FROM agy_actions", [], |r| {
                            r.get::<_, i64>(0)
                        })
                    })
                    .unwrap()
            };
            let body = json!({"expectedHostId":host,"sessionId":sid,"binding":token,"actionId":"drift","kind":"send","text":"probe","objectIds":[]});
            if s.case == ShadowCase::GrantAba {
                change().await;
                let rt = listener.0.clone();
                let (state, d, session, old) =
                    (st.clone(), device.clone(), sid.clone(), token.clone());
                assert!(
                    tokio::task::spawn_blocking(move || dispatch::verify_shadow_launch(
                        &state, &rt, &d, &session, &old
                    ))
                    .await
                    .unwrap()
                    .is_err(),
                    "ABA revived old ticket"
                );
                assert_eq!(
                    request(&app, "antigravity/actions", &cookie, Some(body))
                        .await
                        .status(),
                    409
                );
                assert_eq!(get(&app, &view_path, &cookie).await["sendState"], "ready");
                return;
            }
            if !matches!(
                s.case,
                ShadowCase::HideRegister | ShadowCase::GrantRegister | ShadowCase::HideRegistered
            ) {
                s.pause.store(true, Ordering::SeqCst);
            }
            let barrier = async {
                tokio::task::spawn_blocking(|| shadow().barrier.wait())
                    .await
                    .unwrap();
                assert!(DB.try_lock().is_ok() && transport::LAUNCH_GATE.try_lock().is_ok());
                change().await;
                s.barrier.wait();
            };
            if matches!(s.case, ShadowCase::HideLaunch | ShadowCase::GrantLaunch) {
                let rt = listener.0.clone();
                let (state, d, session) = (st.clone(), device.clone(), sid.clone());
                let verify = tokio::task::spawn_blocking(move || {
                    dispatch::verify_shadow_launch(&state, &rt, &d, &session, &token)
                });
                barrier.await;
                assert!(verify.await.unwrap().is_err(), "drift reached final launch");
                assert_eq!(count(), 0);
                return;
            }
            let messages=format!("session-messages/guarded?agent_type=antigravity&expected_host_id={host}&session_id={sid}");
            if s.case == ShadowCase::HideRegistered {
                FAULT.store(39, Ordering::SeqCst);
            }
            let req = if s.case == ShadowCase::HideMeta {
                FAULT.store(30, Ordering::SeqCst);
                request(&app, &messages, &cookie, None)
            } else if matches!(s.case, ShadowCase::HideView | ShadowCase::GrantView) {
                request(&app, &view_path, &cookie, None)
            } else {
                request(&app, "antigravity/actions", &cookie, Some(body))
            };
            let (_, r) = tokio::join!(barrier, req);
            match s.case {
                ShadowCase::HideRegistered => {
                    assert_eq!(r.status(), 200);
                    loop {
                        let phase = st
                            .store
                            .with(|c| {
                                c.query_row(
                                    "SELECT phase FROM agy_actions WHERE action='drift'",
                                    [],
                                    |r| r.get::<_, String>(0),
                                )
                            })
                            .unwrap();
                        if phase == "notSent" {
                            break;
                        }
                        assert_eq!(phase, "reserved");
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    stage("registered.notSent");
                }
                ShadowCase::GrantView | ShadowCase::GrantRegister => {
                    assert_eq!(r.status(), 409, "superseded grant accepted");
                    assert_eq!(
                        st.store
                            .with(|c| c.query_row(
                                "SELECT count(*) FROM agy_actions WHERE phase!='notSent'",
                                [],
                                |r| r.get::<_, i64>(0)
                            ))
                            .unwrap(),
                        0
                    );
                }
                _ => {
                    assert_eq!(r.status(), 403, "hidden during slow read");
                    let json: Value = serde_json::from_slice(
                        &axum::body::to_bytes(r.into_body(), 1024).await.unwrap(),
                    )
                    .unwrap();
                    assert_eq!(json["reasonCode"], "target_hidden");
                    assert_eq!(count(), 0);
                }
            }
        }
        ShadowCase::SettingsDrift => {
            use std::io::Write;
            dispatch::shadow_pending(&st, &listener.0, &sid, &token);
            let cfg = statusline::statusline_config_path(&s.home);
            let mut settings: Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
            settings["agentViewOnStart"] = json!(true);
            fs::write(&cfg, settings.to_string()).unwrap();
            let file = s
                .home
                .join(".gemini/antigravity-cli/brain/window-a")
                .join(transcript::LOG);
            let mut writer = fs::OpenOptions::new().append(true).open(file).unwrap();
            writeln!(
                writer,
                "{}",
                formal_input(1, chrono::Utc::now().timestamp_micros() as u64)
            )
            .unwrap();
            drop(writer);
            publish_frame("window-a", "idle");
            let blocked = get(&app, &view_path, &cookie).await;
            assert!(blocked["binding"].is_null());
            assert_eq!(
                blocked["operationStatus"]["send"]["reasonCode"],
                "contract_unknown"
            );
            stage("settings.changed.blocked");
            let receipt = format!(
                "antigravity/receipt?expected_host_id={host}&session_id={sid}&action_id=prior"
            );
            assert_eq!(
                get(&app, &receipt, &cookie).await["state"],
                "observed",
                "default change lost original physical"
            );
            assert_eq!(blocked["viewId"], view["viewId"]);
            stage("prior.observed.same_identity");
            let confirm =
                json!({"expectedHostId":host,"sessionId":sid,"actionId":"prior","kind":"observed"});
            assert_eq!(
                request(&app, "antigravity/confirm", &cookie, Some(confirm))
                    .await
                    .status(),
                200
            );
            assert_eq!(get(&app, &receipt, &cookie).await["manualConfirmed"], true);
            assert!(get(&app, &view_path, &cookie).await["binding"].is_null());
            stage("cli.confirmed.still_blocked");
        }
        ShadowCase::AppHistory => {
            let actor = ledger::device_key(&device);
            let archived = format!("agy:app:{}:{}:history", view::seconds(s.born), s.pid);
            for (phase, kind) in [
                ("unknown", "notObserved"),
                ("observed", "observed"),
                ("notSent", "notObserved"),
                ("applied", "observed"),
            ] {
                let scope = ledger::digest("test-scope", &[phase]);
                let audit=st.store.with(|c|{
                    let paired=ledger::grant(c,&device).unwrap();
                    c.execute("INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms,view) VALUES(?1,?2,?3,?4,?5,'send',?6,?3,1,?7)",rusqlite::params![actor,host,phase,archived,scope,ledger::digest("test-fp",&[phase]),ledger::digest("test-view",&[phase])]).unwrap();
                    c.execute("INSERT INTO agy_http_actions(device,host,action,request_digest,token_digest,pairing) VALUES(?1,?2,?3,'r','t',?4)",rusqlite::params![actor,host,phase,paired]).unwrap();
                    c.execute("INSERT INTO agy_lanes(host,scope,waiting_device,waiting_action) VALUES(?1,?2,?3,?4)",rusqlite::params![host,scope,actor,phase]).unwrap();
                    c.query_row("SELECT COUNT(*) FROM write_audit",[],|r|r.get::<_,i64>(0)).unwrap()
                });
                let receipt=format!("antigravity/receipt?expected_host_id={host}&session_id={archived}&action_id={phase}");
                let old = get(&app, &receipt, &cookie).await;
                assert_eq!(old["state"], phase);
                let body = json!({"expectedHostId":host,"sessionId":archived,"actionId":phase,"kind":kind});
                let result = request(&app, "antigravity/confirm", &cookie, Some(body)).await;
                let after = get(&app, &receipt, &cookie).await;
                let unchanged=st.store.with(|c|c.query_row("SELECT (SELECT COUNT(*) FROM write_audit)=?1 AND reason IS NULL AND waiting_action=action AND waiting_device=device FROM agy_actions JOIN agy_lanes USING(host,scope) WHERE action=?2",(audit,phase),|r|r.get::<_,bool>(0))).unwrap();
                assert!(
                    unchanged && old == after,
                    "App confirmation changed audit, reason or lane for {phase}"
                );
                assert_eq!(result.status(), 403);
                let error: Value = serde_json::from_slice(
                    &axum::body::to_bytes(result.into_body(), 1024)
                        .await
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(error["error"], "antigravity_read_only");
                println!("R6|app.{phase}.unchanged");
            }
        }
        ShadowCase::Baseline => {}
        ShadowCase::LockTrace => trace_case(&app, &view_path, &cookie).await,
        ShadowCase::Flow => {
            flow::exercise(&app, &listener, &cookie, &host, &sid, &token, &view_path).await;
            client::finish_twin();
        }
        ShadowCase::Watermark => {
            let body = json!({"expectedHostId":host,"sessionId":sid,"binding":token,"actionId":"shadow-probe","kind":"send","text":"probe","objectIds":[]});
            let r = request(&app, "antigravity/actions", &cookie, Some(body)).await;
            assert_eq!(r.status(), 200);
            let actor = ledger::device_key(&device);
            loop {
                let (phase,reason): (String, Option<String>) = st.store.with(|c| c.query_row(
                    "SELECT phase, reason FROM agy_actions WHERE device=?1 AND host=?2 AND action='shadow-probe'",
                    (&actor,&host), |r| Ok((r.get(0)?,r.get(1)?))
                )).unwrap();
                if phase == "notSent" {
                    assert_eq!(reason.as_deref(), Some("watermark_failed"));
                    assert_eq!(
                        st.store
                            .with(
                                |c| c
                                    .query_row("SELECT COUNT(*) FROM agy_watermarks", [], |r| r
                                        .get::<_, i64>(0))
                            )
                            .unwrap(),
                        0
                    );
                    stage("watermark.rejected");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        ShadowCase::Post => {
            let body = json!({"expectedHostId":host,"sessionId":sid,"binding":token,"actionId":"shadow-probe","kind":"send","text":"probe","objectIds":[]});
            let r = request(&app, "antigravity/actions", &cookie, Some(body)).await;
            panic!("registration boundary was not reached ({})", r.status());
        }
        ShadowCase::Launch | ShadowCase::Revoke => {
            let rt = listener.0.clone();
            let verify = tokio::task::spawn_blocking(move || {
                dispatch::verify_shadow_launch(&st, &rt, &device, &sid, &token)
            });
            if s.case == ShadowCase::Revoke {
                s.barrier.wait();
                let gate = transport::lock_launch_gate();
                setup::disable_takeover_and_revoke_grant_tx(&DB.lock().unwrap()).unwrap();
                drop(gate);
                stage("revoked");
                s.barrier.wait();
                assert!(
                    verify.await.unwrap().is_err(),
                    "launch remained authorized after revocation"
                );
            } else {
                verify.await.unwrap().unwrap();
                stage("launch.verified");
            }
        }
        ShadowCase::Intent => {
            for (raw, expected) in [
                (Some("false"), false),
                (Some("true"), true),
                (None, true),
                (Some("broken"), false),
            ] {
                {
                    let c = DB.lock().unwrap();
                    if let Some(raw) = raw {
                        settings::try_set_setting_conn(&c, setup::TAKEOVER_ENABLED_KEY, raw)
                            .unwrap();
                    } else {
                        c.execute(
                            "DELETE FROM settings WHERE key=?1",
                            [setup::TAKEOVER_ENABLED_KEY],
                        )
                        .unwrap();
                    }
                }
                let v = get(&app, &view_path, &cookie).await;
                assert_eq!(v["sendState"] == "ready", expected);
                let desktop = commands::read_antigravity_cli_setup(None).await.unwrap();
                assert_eq!(
                    desktop.takeover_enabled, expected,
                    "desktop intent conflicts with the control endpoint"
                );
            }
            DB.lock()
                .unwrap()
                .execute(
                    "DELETE FROM settings WHERE key=?1",
                    [setup::TAKEOVER_ENABLED_KEY],
                )
                .unwrap();
            let file = statusline::statusline_config_path(&s.home);
            let original = fs::read(&file).unwrap();
            // 共享档位未变但用户改写其他配置时，未验证归属不得派生。
            let mut unowned = original.clone();
            unowned.push(b' ');
            fs::write(&file, unowned).unwrap();
            assert_ne!(get(&app, &view_path, &cookie).await["sendState"], "ready");
            let mut user: Value = serde_json::from_slice(&original).unwrap();
            user["statusLine"] = json!({"command":"custom"});
            fs::write(&file, user.to_string()).unwrap();
            assert_ne!(get(&app, &view_path, &cookie).await["sendState"], "ready");
            fs::write(&file, original).unwrap();
            setup::write_takeover_enabled(&DB.lock().unwrap(), true).unwrap();
            commands::set_antigravity_dev_test(false, String::new(), None, None)
                .await
                .unwrap();
            assert_ne!(get(&app, &view_path, &cookie).await["sendState"], "ready");
        }
        _ => unreachable!(),
    }
}

// 只接收正式日志出口中的白名单事件。独立子进程独占 logger，不向父进程输出原始内容。
struct TraceLog(std::sync::Mutex<Vec<Value>>);
static TRACE_LOG: TraceLog = TraceLog(std::sync::Mutex::new(Vec::new()));
impl log::Log for TraceLog {
    fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
        meta.target() == "antigravity_trace"
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            self.0
                .lock()
                .unwrap()
                .push(serde_json::from_str(&record.args().to_string()).unwrap());
        }
    }
    fn flush(&self) {}
}

pub(crate) fn trace_capture_start() {
    log::set_logger(&TRACE_LOG).unwrap();
    log::set_max_level(log::LevelFilter::Info);
}

pub(crate) fn trace_events() -> Vec<Value> {
    TRACE_LOG.0.lock().unwrap().clone()
}

async fn trace_case(app: &Router, view_path: &str, cookie: &str) {
    log::set_logger(&TRACE_LOG).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    let (locked, ready) = tokio::sync::oneshot::channel();
    let freeze = tokio::task::spawn_blocking(move || {
        let _guard = setup::lock_setup_op();
        locked.send(()).unwrap();
        let started = Instant::now();
        let wait_for = |event: &str| loop {
            if let Some(e) = TRACE_LOG
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|e| e["node"] == "S1.03" && e["event"] == event)
                .cloned()
            {
                break e;
            }
            assert!(
                started.elapsed() < Duration::from_millis(1500),
                "missing S1.03 while waiting for lock ({event})"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let begin = wait_for("begin");
        stage("trace.wait");
        // 数据库也冻结时，独立监测仍须给出同一节点的超时事件。
        let _db = DB.lock().unwrap();
        let timeout = wait_for("timeout");
        assert_eq!(begin["spanId"], timeout["spanId"]);
        assert_eq!(timeout["reason"], "lock_timeout");
        stage("trace.timeout");
        begin
    });
    ready.await.unwrap();
    let pending = tokio::spawn(commands::read_antigravity_cli_setup(None));
    let begin = freeze.await.unwrap();
    pending.await.unwrap().unwrap();
    {
        let events = TRACE_LOG.0.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e["spanId"] == begin["spanId"])
                .count(),
            2
        );
        for node in ["S1.01", "S1.02", "S1.04"] {
            assert!(events.iter().any(|e| e["node"] == node
                && e["traceId"] == begin["traceId"]
                && e["event"] == "end"));
        }
    }
    stage("trace.released");
    let id = "0123456789abcdeffedcba9876543210";
    let response = traced_request(app, view_path, cookie, None, Some(id)).await;
    assert_eq!(response.status(), 200);
    assert!(response
        .headers()
        .get("X-Tuvis-Trace")
        .is_some_and(|h| h == id));
    let invalid = traced_request(
        app,
        "antigravity/actions",
        cookie,
        Some(json!({"text":"SENTINEL-private"})),
        Some("SENTINEL-invalid"),
    )
    .await;
    assert_eq!(invalid.status(), 400);
    let other = invalid.headers()["X-Tuvis-Trace"].to_str().unwrap();
    assert!(other.len() == 32 && other.bytes().all(|b| b.is_ascii_hexdigit()) && other != id);
    let events = TRACE_LOG.0.lock().unwrap();
    for (node, trace) in [("B3.03", id), ("B3.04", id), ("C1.03", other)] {
        for event in ["begin", "end"] {
            assert!(events
                .iter()
                .any(|e| e["node"] == node && e["traceId"] == trace && e["event"] == event));
        }
    }
    let serialized = serde_json::to_string(&*events).unwrap();
    assert!(
        !serialized.contains("SENTINEL")
            && !serialized.contains("window-a")
            && !serialized.contains(cookie)
    );
    stage("trace.route");
}

async fn peer_case(case: ShadowCase) {
    use crate::services::{
        antigravity_control::peer, antigravity_remote::service_health::ServiceDiagnosis as S,
    };
    let s = shadow();
    let frame = statusline::live_view(
        &hook_listener::default_events_dir(),
        s.pid,
        view::seconds(s.born),
    )
    .unwrap();
    use crate::services::antigravity_control::{
        evidence::{assess_contract, Compatibility as C, Topology},
        Operation,
    };
    let resolve = || peer::resolve(&frame, &s.home);
    let assess = |p: &peer::Peer| assess_contract(p, Topology::AutoStart, Operation::Send);
    let file = s
        .home
        .join(".gemini/antigravity-cli/brain/window-a")
        .join(transcript::LOG);
    match case {
        ShadowCase::Peer1 => {
            let original = resolve().await.unwrap();
            assert_eq!(assess(&original), C::DevOnly);
            let mut changed = original.clone();
            changed.binding.addr.set_port(0);
            assert_ne!(original, changed);
            for change in [0, 1, 2] {
                let mut other = original.clone();
                match change {
                    0 => other.service.pid += 1,
                    1 => other.service.born += 1,
                    _ => other.binding.config.push("other"),
                }
                assert_ne!(original, other);
            }
            assert_eq!(
                peer::check_service_health().await.diagnosis.service,
                S::Healthy
            );
            for fault in [1, 2] {
                FAULT.store(fault, Ordering::SeqCst);
                assert!(resolve().await.is_err());
                assert_eq!(
                    peer::check_service_health().await.diagnosis.service,
                    S::Untrusted
                );
            }
            FAULT.store(0, Ordering::SeqCst);
            assert_eq!(resolve().await.unwrap(), original);
            let image = env::current_exe().unwrap();
            let old = image.with_file_name("unlinked");
            fs::rename(&image, &old).unwrap();
            assert!(resolve().await.is_err());
            fs::copy(&old, &image).unwrap();
            assert!(resolve().await.is_err());
            assert_ne!(
                peer::check_service_health().await.diagnosis.service,
                S::Healthy
            );
        }
        ShadowCase::Peer2 => {
            let saved = fs::read(&file).unwrap();
            fs::write(&file, b"").unwrap();
            let pending = resolve()
                .await
                .expect("trusted old mapped service must bind");
            assert_eq!(assess(&pending), C::Unknown);
            fs::write(&file, saved).unwrap();
            assert_eq!(
                assess(&resolve().await.unwrap()),
                C::Unknown,
                "a timeless user row cannot establish an upgraded contract"
            );
            let formal = |when: String| {
                format!(
                    "{}\n",
                    json!({"type":"USER_INPUT","status":"DONE","step_index":1,"source":"USER_EXPLICIT","created_at":when,"content":"<USER_REQUEST>\nprobe\n</USER_REQUEST>\n<ADDITIONAL_METADATA>synthetic</ADDITIONAL_METADATA>"})
                )
            };
            fs::write(&file, formal("2020-01-01T00:00:00Z".into())).unwrap();
            assert_eq!(assess(&resolve().await.unwrap()), C::Unknown);
            fs::write(
                &file,
                formal(
                    chrono::DateTime::from_timestamp_micros(frame.order as i64)
                        .unwrap()
                        .to_rfc3339(),
                ),
            )
            .unwrap();
            assert_eq!(
                assess(&resolve().await.unwrap()),
                C::Unknown,
                "the reply must be complete"
            );
            let when = chrono::DateTime::from_timestamp_micros(frame.order as i64)
                .unwrap()
                .to_rfc3339();
            let reply = json!({"type":"PLANNER_RESPONSE","status":"DONE","step_index":2,"created_at":when,"content":"ok"});
            fs::write(&file, format!("{}{reply}\n", formal(when))).unwrap();
            let peer = resolve().await.unwrap();
            assert_eq!(peer, pending);
            assert_ne!(peer.binding.mapped, peer.binding.installed);
            assert_eq!(assess(&peer), C::DevOnly);
            assert_eq!(
                assess_contract(&peer, Topology::AutoStart, Operation::Approve),
                C::Unknown
            );
            let mut unknown = peer.clone();
            unknown.binding.service_version = semver::Version::new(1, 5, 30);
            assert_eq!(assess(&unknown), C::Unknown);
            let original_record = fs::read(&file).unwrap();
            FAULT.store(25, Ordering::SeqCst);
            let unavailable = resolve()
                .await
                .expect("missing CDHash must leave the original service bound");
            assert_eq!(unavailable, peer);
            assert_eq!(assess(&unavailable), C::Unknown);
            FAULT.store(0, Ordering::SeqCst);
            let restored = resolve().await.unwrap();
            assert_eq!(restored, peer);
            assert_eq!(assess(&restored), C::DevOnly);
            assert_eq!(fs::read(&file).unwrap(), original_record);
            FAULT.store(24, Ordering::SeqCst);
            assert!(!resolve().await.is_ok_and(|p| assess(&p) == C::DevOnly));
            FAULT.store(0, Ordering::SeqCst);
            let old = s.home.join(".local/bin/agy.1700000000000000000.old");
            let moved = old.with_file_name("elsewhere");
            fs::rename(&old, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &old).unwrap();
            assert!(resolve().await.is_err());
        }
        ShadowCase::Peer3 => {
            let old = resolve().await.unwrap();
            let previous = peer::check_service_health().await;
            stage("peer.replace");
            let start = Instant::now();
            let raw = loop {
                if let Ok(raw) = fs::read_to_string(s.home.join("rejoin")) {
                    break raw;
                }
                assert!(start.elapsed() < Duration::from_secs(6));
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let mut parts = raw.split_whitespace();
            let pid = parts.next().unwrap().parse().unwrap();
            let addr: SocketAddr = parts.next().unwrap().parse().unwrap();
            assert!(addr.ip().is_loopback());
            let b = view::process(parts.next().unwrap().parse().unwrap()).unwrap();
            let _a = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap();
            REPLACEMENT.set((pid, addr)).unwrap();
            assert!(resolve().await.is_err());
            let waiting = peer::check_service_health_for_window(&frame, &s.home).await;
            assert!(!waiting.diagnosis.connected && waiting.recovery.old_frame_only);
            assert_eq!(
                waiting.recovery.previous_service,
                previous.recovery.current_service
            );
            assert!(waiting.recovery.generation_changed);
            assert_eq!(waiting.recovery.other_connected_clients, Some(1));
            let publish = |pid, born, root: &str| {
                let dir = hook_listener::default_events_dir();
                let sl = hook_listener::parse_statusline_stdin(
                    &json!({"conversation_id":root,"status":"idle"}).to_string(),
                )
                .unwrap();
                let order = chrono::Utc::now().timestamp_micros() as u64;
                assert!(view::publish(
                    &dir,
                    pid,
                    born,
                    order,
                    Some(&sl),
                    view::seconds(order) as i64
                )
                .unwrap());
                statusline::live_view(&dir, pid, view::seconds(born)).unwrap()
            };
            let second = publish(b.pid, b.born, "window-b");
            let other = peer::resolve(&second, &s.home).await.unwrap();
            assert_eq!(other.service.pid, pid);
            assert!(resolve().await.is_err());
            let fresh = publish(s.pid, s.born, "window-a");
            let new = peer::resolve(&fresh, &s.home).await.unwrap();
            assert_ne!(new, old);
            assert_eq!(new.service, other.service);
            assert!(
                peer::check_service_health_for_window(&fresh, &s.home)
                    .await
                    .diagnosis
                    .connected
            );
        }
        ShadowCase::Peer4 => {
            for (fault, expected) in [
                (3, S::NotStarted),
                (4, S::Starting),
                (5, S::AuthTimeout),
                (6, S::AuthRejected),
                (7, S::Untrusted),
                (8, S::Unreachable),
                (0, S::Healthy),
            ] {
                FAULT.store(fault, Ordering::SeqCst);
                assert_eq!(
                    peer::check_service_health().await.diagnosis.service,
                    expected
                );
                assert_eq!(resolve().await.is_ok(), fault == 0);
            }
            let actual = commands::recheck_antigravity_service().await.unwrap();
            assert!(!actual.reopen_window && !actual.can_resume_send);
        }
        ShadowCase::Peer6 => {
            for (fault, expected) in [
                (20, S::Untrusted),
                (26, S::AuthRejected),
                (27, S::AuthTimeout),
            ] {
                let count = TOTAL_PROBES.load(Ordering::SeqCst);
                FAULT.store(fault, Ordering::SeqCst);
                let health = peer::check_service_health_for_window(&frame, &s.home).await;
                assert_eq!(
                    health.diagnosis.service, expected,
                    "last status must determine health"
                );
                assert!(
                    health.bound.is_none()
                        && !health.diagnosis.connected
                        && !health.recovery.window_rejoined
                );
                assert_eq!(TOTAL_PROBES.load(Ordering::SeqCst), count + 2);
                let plan = crate::services::antigravity_remote::service_health::plan_recovery(
                    &health.observation,
                    &health.diagnosis,
                    &health.recovery,
                );
                assert!(!plan.reopen_window && !plan.can_resume_send);
            }
            FAULT.store(20, Ordering::SeqCst);
            assert!(
                resolve().await.is_err(),
                "a status change during help verification escaped the last observation"
            );
        }
        ShadowCase::Peer7 => {
            let original = resolve().await.unwrap();
            let addr: SocketAddr = fs::read_to_string(s.home.join("alternate"))
                .unwrap()
                .parse()
                .unwrap();
            assert!(addr.ip().is_loopback());
            let _socket = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap();
            let refresh = || {
                let sl = hook_listener::parse_statusline_stdin(
                    r#"{"conversation_id":"window-a","status":"idle"}"#,
                )
                .unwrap();
                let dir = hook_listener::default_events_dir();
                let order = chrono::Utc::now().timestamp_micros() as u64;
                assert!(view::publish(
                    &dir,
                    s.pid,
                    s.born,
                    order,
                    Some(&sl),
                    view::seconds(order) as i64
                )
                .unwrap());
                statusline::live_view(&dir, s.pid, view::seconds(s.born)).unwrap()
            };
            let count = TOTAL_PROBES.load(Ordering::SeqCst);
            FAULT.store(28, Ordering::SeqCst);
            let changed = peer::check_service_health_for_window(&frame, &s.home).await;
            assert_ne!(
                changed.diagnosis.service,
                S::Healthy,
                "the first service snapshot cannot survive a replacement"
            );
            assert!(changed.bound.is_none() && changed.recovery.generation_changed);
            assert_eq!(TOTAL_PROBES.load(Ordering::SeqCst), count + 2);
            let plan = crate::services::antigravity_remote::service_health::plan_recovery(
                &changed.observation,
                &changed.diagnosis,
                &changed.recovery,
            );
            assert!(!plan.reopen_window && !plan.can_resume_send);
            FAULT.store(21, Ordering::SeqCst);
            assert!(
                resolve().await.is_err(),
                "same process changed endpoint with a stale frame"
            );
            let fresh = refresh();
            let alternate = peer::resolve(&fresh, &s.home).await.unwrap();
            assert_ne!(original, alternate);
            FAULT.store(0, Ordering::SeqCst);
            assert!(peer::resolve(&fresh, &s.home).await.is_err());
            let returned = peer::resolve(&refresh(), &s.home).await.unwrap();
            assert_ne!(
                returned, original,
                "old ticket revived after endpoint round trip"
            );
        }
        ShadowCase::Peer8 => {
            let sid = format!("agy:cli:{}:{}:window-a", view::seconds(s.born), s.pid);
            let result = commands::read_antigravity_cli_setup(Some(sid))
                .await
                .unwrap();
            assert_eq!(result.service_state.as_deref(), Some("auth_rejected"));
            assert_eq!(
                fs::read_to_string(s.home.join("attempts"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
        }
        ShadowCase::Peer9 => {
            FAULT.store(22, Ordering::SeqCst);
            assert!(peer::resolve(&frame, &s.home).await.is_err());
            assert_eq!(
                peer::check_service_health().await.diagnosis.service,
                S::AuthRejected
            );
            FAULT.store(23, Ordering::SeqCst);
            assert_ne!(
                peer::check_service_health().await.diagnosis.service,
                S::Healthy
            );
        }
        ShadowCase::Peer5 => {
            let saved = fs::read(&file).unwrap();
            let original = resolve().await.unwrap();
            assert_eq!(assess(&original), C::DevOnly);
            fs::write(&file, [saved.as_slice(), b"{"].concat()).unwrap();
            let partial = resolve().await.unwrap();
            assert_eq!(partial, original);
            assert_eq!(assess(&partial), C::Unknown);
            fs::write(&file, b"{\"type\":\"USER_INPUT\",\"status\":\"DONE\"}\n").unwrap();
            assert_eq!(assess(&resolve().await.unwrap()), C::Incompatible);
            fs::write(&file, saved).unwrap();
            assert_eq!(assess(&resolve().await.unwrap()), C::DevOnly);
            assert!(quota::trusted_delivery_program().await.is_ok());
            for fault in [10, 11, 12] {
                FAULT.store(fault, Ordering::SeqCst);
                assert_eq!(assess(&resolve().await.unwrap()), C::Incompatible);
                assert!(
                    quota::trusted_delivery_program().await.is_err(),
                    "missing or changed interactive contract"
                );
            }
        }
        _ => unreachable!(),
    }
    assert_eq!(
        DB.lock()
            .unwrap()
            .query_row("SELECT count(*) FROM agy_actions", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

pub(crate) fn slow_service_probe() -> bool {
    SHADOW.get().is_some_and(|s| s.case == ShadowCase::Peer8)
}

fn formal_input(index: u64, order: u64) -> Value {
    let when = chrono::DateTime::from_timestamp_micros(order as i64)
        .unwrap()
        .to_rfc3339();
    json!({"conversation_id":"window-a","step_index":index,"type":"USER_INPUT","status":"DONE","source":"USER_EXPLICIT","created_at":when,"content":"<USER_REQUEST>\nprobe\n</USER_REQUEST>\n<ADDITIONAL_METADATA>synthetic</ADDITIONAL_METADATA>"})
}

pub fn publish_frame(root: &str, status: &str) {
    use std::io::Write;
    let home = dirs::home_dir().unwrap();
    assert!(home == app_data_home() && home == env::current_dir().unwrap());
    assert!(home
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("agy-r6-"));
    assert_eq!(env::current_exe().unwrap(), home.join(".local/bin/agy"));
    let helper = setup::installed_helper_for_home(&home);
    let bundled = home.join(".local/bin/tuvis-hook-listener");
    assert!(hook_listener::install_record::verified_helper(&helper, &bundled).is_some());
    let mut cmd = std::process::Command::new(helper);
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            json!({"conversation_id":root,"agent_state":status,"task_count":0})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success() && result.stdout.is_empty() && result.stderr.is_empty());
}

struct Twin {
    child: std::process::Child,
    born: u64,
    output: std::io::BufReader<std::process::ChildStdout>,
}

impl Twin {
    fn join(delivery: bool) -> Self {
        let mut cmd = std::process::Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "shadow_second_window",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("R6_CHILD", "window-b")
        .env("R6_TWINS", "1");
        if !delivery {
            g1::twin_args(&mut cmd);
        }
        if delivery {
            cmd.args([
                "--",
                "--server",
                "--conversation",
                "window-a",
                "--prompt-interactive=probe",
            ]);
        }
        let mut child = cmd
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let output = std::io::BufReader::new(child.stdout.take().unwrap());
        let born = view::process(child.id()).unwrap().born;
        let mut x = Self {
            child,
            born,
            output,
        };
        x.wait("joined");
        x
    }
    fn wait(&mut self, event: &str) {
        use std::io::BufRead;
        let mut line = String::new();
        while !line.contains(&format!("R6|{event}")) {
            assert_ne!(self.output.read_line(&mut line).unwrap(), 0);
        }
    }
    fn publish(&mut self, root: &str) {
        use std::io::Write;
        writeln!(self.child.stdin.as_mut().unwrap(), "{root}").unwrap();
        self.wait("published");
    }
}
impl Drop for Twin {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        self.child.wait().unwrap();
    }
}

fn check_late_summary() {
    use crate::monitor::antigravity::{
        discovery::SummaryRecord,
        status::{evaluate_status, StatusEvalInput},
    };
    use crate::session::ProcessForm;
    let frame = statusline::StatusLineFrame {
        conversation_id: "window-a".into(),
        status: Some("idle".into()),
        cycle_mode: None,
        artifact_count: None,
        tool_confirmation_pending: None,
        task_count: Some(0),
        has_running_subagent: None,
        ts: 110,
        generation_ts: Some(100),
    };
    let row = SummaryRecord {
        form: ProcessForm::Cli,
        conversation_id: "window-a".into(),
        root_conversation_id: None,
        title: None,
        project_path: None,
        run_state: Some("IDLE".into()),
        not_fully_idle: Some(false),
        killed: Some(false),
        app_data_dir: None,
        artifact_count: None,
        updated_at: Some(111),
        last_user_input_ts: Some(108),
    };
    let mut input = StatusEvalInput {
        form: ProcessForm::Cli,
        host_alive: true,
        host_generation_ts: 100,
        current_execution_num: None,
        hooks: &[],
        statusline: Some(&frame),
        summary: Some(&row),
        active_subagent_count: 0,
        has_running_subagent: false,
        now_ts: 113,
        stop_grace_secs: 1,
        silent_recheck_secs: 8,
    };
    assert!(
        !evaluate_status(&input).status_uncertain,
        "same-turn idle frame lost"
    );
    input.statusline = None;
    assert!(evaluate_status(&input).status_uncertain);
}

pub(crate) fn current_hosts() -> Option<Vec<(u32, u64)>> {
    let a = SHADOW.get()?;
    Some(
        std::iter::once((a.pid, view::seconds(a.born)))
            .chain(
                WINDOW_B
                    .get()
                    .map(|&(pid, born)| (pid, view::seconds(born))),
            )
            .collect(),
    )
}

/// 去掉 Rust 测试运行器的固定参数，只把影子副本携带的 CLI 参数交给正式分型。
pub(crate) fn host_args<'a>(p: &view::Process, args: &'a [String]) -> &'a [String] {
    if is_host_image(&p.exe)
        && args.len() >= 5
        && args[0] == "--exact"
        && matches!(args[1].as_str(), "shadow_case" | "shadow_second_window")
        && args[2..5] == ["--ignored", "--nocapture", "--test-threads=1"]
    {
        if args.len() == 5 {
            return &[];
        }
        if args[5] == "--" {
            return &args[6..];
        }
    }
    args
}

fn verify_quiet_board(order: u64) {
    use crate::{
        adapter::{antigravity::find_sessions_with_roots, AgentProcess},
        session::{ProcessForm, SessionStatus},
    };
    let s = shadow();
    let root = s.home.join(".gemini/antigravity-cli");
    let dir = hook_listener::default_events_dir();
    let client = AgentProcess {
        pid: s.pid,
        form: ProcessForm::Cli,
        cpu_usage: 0.,
        cwd: Some(s.home.clone()),
        exe: Some(env::current_exe().unwrap()),
    };
    let at = view::seconds(order) as i64;
    let scan = || {
        let cards = find_sessions_with_roots(
            std::slice::from_ref(&client),
            &s.home,
            &dir,
            &[(s.pid, view::seconds(s.born))].into(),
            at + 26 * 3600,
            &Default::default(),
        );
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].pid, s.pid);
        cards[0].status.clone()
    };
    assert_eq!(scan(), SessionStatus::Idle);
    let db = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
    db.execute_batch("CREATE TABLE conversation_summaries(conversation_id TEXT PRIMARY KEY,parent_conversation_id TEXT,title TEXT,workspace_uris TEXT,status TEXT,not_fully_idle INTEGER,killed INTEGER,app_data_dir TEXT,last_modified_time INTEGER)").unwrap();
    db.execute("INSERT INTO conversation_summaries VALUES('window-a',NULL,NULL,NULL,'IDLE',0,1,'antigravity-cli',?1)",[at+3600]).unwrap();
    let killed = scan();
    db.execute_batch("UPDATE conversation_summaries SET killed=0,status='RUNNING'")
        .unwrap();
    let running = scan();
    db.execute_batch("DELETE FROM conversation_summaries")
        .unwrap();
    fs::create_dir_all(root.join("conversations")).unwrap();
    let steps = rusqlite::Connection::open(root.join("conversations/window-a.db")).unwrap();
    steps.execute_batch("CREATE TABLE steps(idx INTEGER PRIMARY KEY,step_type INTEGER,status INTEGER,metadata BLOB)").unwrap();
    let mut sec = (at + 3600) as u64;
    let mut bytes = vec![8u8];
    while sec >= 128 {
        bytes.push(((sec & 127) | 128) as u8);
        sec >>= 7;
    }
    bytes.push(sec as u8);
    let mut meta = vec![10, bytes.len() as u8];
    meta.extend(bytes);
    meta.extend_from_slice(&[34, 6, 10, 4, b'i', b'd', b'-', b'1']);
    steps
        .execute("INSERT INTO steps VALUES(1,21,9,?1)", [&meta])
        .unwrap();
    let waiting = scan();
    assert_eq!(
        (killed, running, waiting),
        (
            SessionStatus::Waiting,
            SessionStatus::Processing,
            SessionStatus::Waiting
        )
    );
}

#[path = "r6_harness/pretool.rs"]
pub mod pretool;

#[path = "r6_harness/client.rs"]
pub(crate) mod client;
#[path = "r6_harness/flow.rs"]
pub(crate) mod flow;
