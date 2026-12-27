//! 仅管控本测试创建的同一测试程序副本。外部 CLI 子进程实现已限定的参数协议。
use super::*;
use crate::services::antigravity_control::approval_setup;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Child, Command, Stdio},
    sync::{mpsc, TryLockError},
};
pub(super) const ROOT: &str = "10000000-0000-4000-8000-000000000001";
static IMAGE: OnceLock<(PathBuf, quota::ProgramStamp)> = OnceLock::new();
pub(in crate::remote) fn active() -> bool {
    IMAGE.get().is_some()
}
pub(super) fn is_host_image(path: &Path) -> bool {
    IMAGE.get().is_some_and(|(exe, stamp)| {
        path == exe && quota::VerifiedCli::pin(exe.clone()).is_ok_and(|c| &c.stamp == stamp)
    })
}
fn home() -> PathBuf {
    let home = dirs::home_dir().unwrap();
    let root = home.parent().unwrap();
    assert!(root
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("agy-r6-pretool-"));
    assert_eq!(
        root.parent(),
        Some(env::temp_dir().canonicalize().unwrap().as_path())
    );
    assert!(
        home == root.join("home")
            && home == app_data_home()
            && home == env::current_dir().unwrap()
            && home.canonicalize().unwrap() == home
    );
    for k in ["HOME", "TUVIS_HOME", "CFFIXED_USER_HOME", "USERPROFILE"] {
        assert_eq!(env::var_os(k).unwrap(), home.as_os_str());
    }
    home
}
fn fixture_db(path: &Path, case: &str, ts: i64) {
    fn meta(mut n: u64) -> Vec<u8> {
        let mut t = vec![8];
        while n > 127 {
            t.push((n as u8 & 127) | 128);
            n >>= 7;
        }
        t.push(n as u8);
        [vec![10, t.len() as u8], t].concat()
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE steps(idx INTEGER PRIMARY KEY,step_type,status INTEGER,metadata BLOB)",
    )
    .unwrap();
    db.execute("INSERT INTO steps VALUES (0,14,3,?1)", [meta(ts as u64)])
        .unwrap();
    if case == "missing_step" {
        return;
    }
    let mut tool = meta(ts as u64);
    tool.extend_from_slice(b"\x22\x10\x0a\x03abc\x12\x09read_file");
    if case == "wrong_id" {
        let i = tool.len() - 12;
        tool[i] = b'z';
    }
    db.execute(
        "INSERT INTO steps VALUES (?1,'READ_FILE',?2,?3)",
        (
            if case == "wrong_step" { 3 } else { 2 },
            if case == "completed" { 3 } else { 2 },
            tool,
        ),
    )
    .unwrap();
    if case == "wrong_kind" {
        db.execute("UPDATE steps SET step_type='RUN_COMMAND' WHERE idx=2", [])
            .unwrap();
    }
}
fn window(home: &Path, case: &str) {
    let addr: SocketAddr = env::var("PB_PEER").unwrap().parse().unwrap();
    assert!(addr.ip().is_loopback());
    let _socket = TcpStream::connect(addr).unwrap();
    let dir = home.join(".gemini/antigravity-cli");
    let artifact = dir.join("brain").join(ROOT);
    let path = artifact.join(transcript::LOG);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let now = chrono::Utc::now();
    let mut row = formal_input(0, now.timestamp_micros() as u64);
    row["conversation_id"] = json!(ROOT);
    let args = json!({"Path":home.join("demo.txt"),"StartLine":1,"EndLine":2});
    let mut plan = json!({"type":"PLANNER_RESPONSE","status":"DONE","step_index":1,"created_at":row["created_at"],"tool_calls":[{"id":"abc","name":"read_file","args":args}]});
    if case == "wrong_args" {
        plan["tool_calls"][0]["args"]["EndLine"] = json!(3);
    }
    if case == "missing_plan" {
        fs::write(&path, format!("{row}\n")).unwrap();
    } else {
        fs::write(&path, format!("{row}\n{plan}\n")).unwrap();
    }
    fixture_db(
        &dir.join(format!("conversations/{ROOT}.db")),
        case,
        now.timestamp(),
    );
    publish_frame(ROOT, "working");
    println!("ready");
    if case == "service" {
        let _ = std::io::stdin().read(&mut [0]);
        return;
    }
    helper_call(home, case);
}
fn helper_call(home: &Path, case: &str) {
    let artifact = home.join(".gemini/antigravity-cli/brain").join(ROOT);
    let path = artifact.join(transcript::LOG);
    let args = json!({"Path":home.join("demo.txt"),"StartLine":1,"EndLine":2});
    let mut input = std::io::stdin();
    input.read_exact(&mut [0]).unwrap();
    let mut event = json!({"hookEventName":"PreToolUse","conversationId":ROOT,"rootConversationId":ROOT,"workspacePaths":[home],"cwd":home,
        "artifactDirectoryPath":artifact,"transcriptPath":path,"modelName":"synthetic","stepIdx":2,"toolCall":{"id":"abc","name":"read_file","args":args}});
    let launch = |event: &Value| {
        let mut child = Command::new(home.join(".local/bin/tuvis-agy-approval"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        child
    };
    let mut child = launch(&event);
    println!("started");
    if matches!(case, "disconnect" | "post_disconnect" | "duplicate") {
        input.read_exact(&mut [0]).unwrap();
        if matches!(case, "disconnect" | "post_disconnect") {
            child.kill().unwrap();
        } else {
            assert!(launch(&event).wait_with_output().unwrap().stdout.is_empty());
        }
        println!("second");
    }
    let out = child.wait_with_output().unwrap();
    let answer = match out.stdout.as_slice() {
        b"" => "default",
        br#"{"decision":"auto_approve"}"# => "approved",
        br#"{"decision":"deny"}"# => "rejected",
        _ => panic!("unexpected output"),
    };
    println!("{answer}");
    if matches!(case, "post_new_object" | "pc_new_object") {
        input.read_exact(&mut [0]).unwrap();
        let db = rusqlite::Connection::open(
            home.join(format!(".gemini/antigravity-cli/conversations/{ROOT}.db")),
        )
        .unwrap();
        let mut meta: Vec<u8> = db
            .query_row("SELECT metadata FROM steps WHERE idx=2", [], |row| {
                row.get(0)
            })
            .unwrap();
        let i = meta.windows(3).position(|s| s == b"abc").unwrap();
        meta[i..i + 3].copy_from_slice(b"def");
        db.execute("UPDATE steps SET metadata=?1 WHERE idx=2", [meta])
            .unwrap();
        let text = fs::read_to_string(&path)
            .unwrap()
            .replace("\"abc\"", "\"def\"");
        fs::write(&path, text).unwrap();
        event["toolCall"]["id"] = json!("def");
        let second = launch(&event);
        println!("second");
        let answer = second.wait_with_output().unwrap();
        assert!(answer.stdout == br#"{"decision":"deny"}"#);
        println!("rejected");
    }
    if case == "after_consumption" {
        input.read_exact(&mut [0]).unwrap();
        assert!(launch(&event).wait_with_output().unwrap().stdout.is_empty());
        println!("second");
    }
    let _ = input.read(&mut [0]);
}
struct Owned(Child);
impl Drop for Owned {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
static BLOCKED: AtomicBool = AtomicBool::new(false);
struct Capture;
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        if r.target() == "tuvis::pretool" {
            let reason = r.args().to_string();
            assert!(
                reason.len() < 80 && reason.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            );
            eprintln!("AP05 reason {reason}");
            if matches!(
                reason.as_str(),
                "approval_step_missing"
                    | "approval_call_changed"
                    | "approval_plugins"
                    | "approval_test_restart_required"
                    | "approval_plan_missing"
                    | "approval_step_ended"
            ) {
                BLOCKED.store(true, Ordering::Release);
            }
        }
    }
    fn flush(&self) {}
}
pub fn child() {
    let exe = env::current_exe().unwrap();
    if exe.ends_with("agy")
        && env::args()
            .skip(1)
            .eq(["plugin", "list", "--json"].map(str::to_string))
    {
        let dir = env::current_dir().unwrap();
        assert_eq!(exe, dir.join(".local/bin/agy"));
        assert!(dir
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("agy-r6-pretool-"));
        match fs::read_to_string(dir.join("inventory"))
            .unwrap_or_default()
            .as_str()
        {
            "plugins" => println!("[{{}}]"),
            "plugin_error" => std::process::exit(1),
            "plugin_timeout" => std::thread::sleep(Duration::from_secs(6)),
            _ => println!("[]"),
        }
        return;
    }
    let home = home();
    let case = env::var("PB_CASE").unwrap();
    let image = home.join(".local/bin/agy");
    if exe == image {
        if env::var_os("PB_PEER").is_some() {
            return window(&home, &case);
        }
        let daemon = home.join(".gemini/antigravity-cli/daemon");
        fs::create_dir_all(&daemon).unwrap();
        let lock = fs::File::create(daemon.join("cli-server.lock")).unwrap();
        lock.try_lock().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        println!("{}", listener.local_addr().unwrap());
        let _pair = listener.accept().unwrap();
        if case == "service" {
            return helper_call(&home, &case);
        }
        let _ = std::io::stdin().read(&mut [0]);
        return;
    }
    assert_eq!(exe, home.join(".local/bin/tuvis"));
    log::set_logger(&Capture).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    if case == "recover" {
        assert!(home.join(".tuvis/tuvis.db").is_file());
        assert!(ledger::start_global(&DB).unwrap());
        assert!(approval_setup::subscribe().borrow().is_none());
        assert_action("unknown", "restartDispatching", 1);
        let revision = approval_setup::read().unwrap().revision.unwrap();
        approval_setup::clear(&revision).unwrap();
        return;
    }
    assert!(!home.join(".tuvis").exists());
    assert!(fs::read(&exe).unwrap() == fs::read(&image).unwrap());
    let cli = quota::VerifiedCli::pin(image.clone()).unwrap();
    assert!(IMAGE.set((image, cli.stamp)).is_ok());
    assert!(ledger::start_global(&DB).unwrap());
    {
        let c = DB.lock().unwrap();
        assert_eq!(pairing::device_count(&c), 0);
        agent_tool::set_tool_enabled_conn(&c, "antigravity", true);
        settings::try_set_setting_conn(&c, super::super::KEY_HOST_NAME, "shadow").unwrap();
        setup::write_takeover_enabled(&c, true).unwrap();
    }
    fs::create_dir_all(home.join(".git")).unwrap();
    let helper = crate::monitor::hooks::install_hook_listener_helper().unwrap();
    let file = statusline::statusline_config_path(&home);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, r#"{"sharedServer":"auto-start"}"#).unwrap();
    let result = setup::configure_in_with_intent(
        &home,
        &helper,
        false,
        |_, _| Err("unexpected"),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(result.statusline, "managed");
    let (start, wait) = tokio::sync::oneshot::channel();
    let (done, finished) = std::sync::mpsc::sync_channel(1);
    let task = tauri::async_runtime::spawn(async move {
        wait.await.unwrap();
        exercise_case(home, case).await;
        done.send(()).unwrap();
    });
    let handle = super::super::ServerHandle {
        task,
        tunnel_owner: 0,
    };
    assert!(super::super::SERVER_HANDLE
        .lock()
        .unwrap()
        .replace(handle)
        .is_none());
    start.send(()).unwrap();
    finished.recv_timeout(Duration::from_secs(100)).unwrap();
    let task = super::super::SERVER_HANDLE
        .lock()
        .unwrap()
        .take()
        .unwrap()
        .into_task();
    tauri::async_runtime::block_on(task).unwrap();
}
async fn pc_http_pair(app: &Router, pin: &str) -> String {
    let req = Request::builder()
        .method("POST")
        .uri("/m/api/v1/pair/pin")
        .header("content-type", "application/json")
        .header("user-agent", "pc-isolated-second")
        .extension(ConnectInfo(
            "127.0.0.1:12346".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::from(
            json!({"pin":pin,"name":"secondary"}).to_string(),
        ))
        .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), 200);
    r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

async fn pc_http(app: &Router, path: &str, cookie: &str, body: Option<Value>) -> (u16, Value) {
    let req = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(format!("/m/api/v1/{path}"))
        .header("content-type", "application/json")
        .header("cookie", cookie)
        .header("X-Tuvis-Pretool", "read-file-v1")
        .extension(ConnectInfo(
            "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
        ))
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    (
        r.status().as_u16(),
        serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 65536).await.unwrap())
            .unwrap_or(Value::Null),
    )
}

fn browser_kind() -> Option<&'static str> {
    if !active() {
        return None;
    }
    match env::var("PB_CASE").as_deref() {
        Ok("pc_browser_approve") => Some("approve"),
        Ok("pc_browser_reject") => Some("reject"),
        _ => None,
    }
}
pub(in crate::remote) fn browser_board() -> Option<crate::adapter::scan_bus::RemoteSessionSnapshot>
{
    browser_kind()?;
    let snap = snapshot();
    Some(crate::adapter::scan_bus::RemoteSessionSnapshot {
        version: u64::from(snap.is_some()),
        window_creations: snap
            .as_ref()
            .map(|s| s.window_creations.clone())
            .unwrap_or_default(),
        data: snap
            .map(|s| s.data)
            .unwrap_or(crate::session::SessionsResponse {
                sessions: vec![],
                total_count: 0,
                waiting_count: 0,
            }),
    })
}
struct Browser {
    server: tokio::task::JoinHandle<()>,
    child: tokio::process::Child,
    input: tokio::process::ChildStdin,
    output: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
}
impl Drop for Browser {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Browser {
    async fn next(&mut self) -> String {
        loop {
            let line = tokio::time::timeout(Duration::from_secs(35), self.output.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Some(code) = line
                .strip_prefix("http.")
                .and_then(|n| n.parse::<u16>().ok())
            {
                println!("PC response {code}");
                continue;
            }
            assert!(
                line == "paired"
                    || line == "done"
                    || line
                        .strip_prefix("failed.")
                        .is_some_and(|v| v.len() < 16 && v.bytes().all(|c| c.is_ascii_lowercase()))
            );
            return line;
        }
    }
    async fn start(app: Router, kind: &str, pin: &str) -> Self {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        assert_eq!(browser_kind(), Some(kind));
        assert!(SHADOW.get().is_none());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        // 只允许一次配对、一次同类待办 POST。其余请求保持原产品鉴权和响应。
        let app = app.layer(axum::middleware::from_fn(browser_gate));
        let server = tokio::spawn(async move {
            axum::serve(
                socket,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("tests/browser/agy-r6-pretool.mjs");
        let mut child = tokio::process::Command::new("node")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let output = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let init = json!({"origin":format!("http://{addr}"),"pin":pin,"kind":kind});
        input
            .write_all(format!("{init}\n").as_bytes())
            .await
            .unwrap();
        let mut result = Self {
            server,
            child,
            input,
            output,
        };
        assert_eq!(result.next().await, "paired");
        println!("PC isolated assets and real pairing passed");
        result
    }
    async fn exercise(&mut self, sid: &str) {
        use tokio::io::AsyncWriteExt;
        self.input
            .write_all(format!("{}\n", json!({"sid":sid})).as_bytes())
            .await
            .unwrap();
        assert_eq!(self.next().await, "done");
        assert!(self.child.wait().await.unwrap().success());
        assert_eq!(BROWSER_WRITES.load(Ordering::SeqCst), 1);
    }
}
static BROWSER_WRITES: AtomicUsize = AtomicUsize::new(0);
static BROWSER_PAIRS: AtomicUsize = AtomicUsize::new(0);
async fn browser_gate(
    req: Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::{http::Method, response::IntoResponse};
    let allowed = match (req.method(), req.uri().path()) {
        (&Method::GET | &Method::HEAD, _) => true,
        (&Method::POST, "/m/api/v1/pair/pin") => BROWSER_PAIRS.fetch_add(1, Ordering::SeqCst) == 0,
        (&Method::POST, "/m/api/v1/antigravity/actions") => {
            BROWSER_WRITES.fetch_add(1, Ordering::SeqCst) == 0
        }
        _ => false,
    };
    if !allowed {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

async fn exercise_case(home: PathBuf, case: String) {
    let st = super::super::native_state();
    let listener = Listener::new(true);
    let app = server::static_with_runtime(st.clone(), listener.0.clone());
    let pin = pin::generate_pin();
    pin::set_pin(&pin);
    let mut browser = if let Some(kind) = browser_kind() {
        Some(Browser::start(app.clone(), kind, &pin).await)
    } else {
        None
    };
    let cookie = if browser.is_some() {
        let db = DB.lock().unwrap();
        assert_eq!(pairing::device_count(&db), 1);
        let id: String = db
            .query_row("SELECT id FROM remote_devices WHERE revoked=0", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(pairing::device_valid(
            &db,
            &id,
            chrono::Utc::now().timestamp_millis()
        ));
        format!("mam_device={id}")
    } else {
        let r = request(&app, "pair/pin", "", Some(json!({"pin":pin}))).await;
        assert_eq!(r.status(), 200);
        r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    };
    let cookie = cookie.as_str();
    let device = cookie.strip_prefix("mam_device=").unwrap().to_owned();
    let file = home.join("demo.txt");
    fs::write(&file, "sample\nsecond\n").unwrap();
    fs::create_dir_all(hook_listener::default_events_dir()).unwrap();
    let host = commands::current_host_id().unwrap();
    let image = home.join(".local/bin/agy");
    let mut cmd = Command::new(image);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .env_remove("PB_PEER");
    let old_service = if case == "old_service" {
        Some(Owned(cmd.spawn().unwrap()))
    } else {
        None
    };
    let config_path = statusline::statusline_config_path(&home);
    let before = fs::read(&config_path).unwrap();
    let revision = if case == "pc_default" {
        String::new()
    } else {
        approval_setup::enable(device.clone(), file.clone())
            .await
            .unwrap()
            .revision
            .unwrap()
    };
    assert!(approval_setup::subscribe().borrow().is_none());
    let mut service = old_service.unwrap_or_else(|| Owned(cmd.spawn().unwrap()));
    let mut service_lines = BufReader::new(service.0.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok);
    let addr: SocketAddr = service_lines.next().unwrap().parse().unwrap();
    assert!(addr.ip().is_loopback());
    let mut window = Owned(cmd.env("PB_PEER", addr.to_string()).spawn().unwrap());
    let mut lines = BufReader::new(window.0.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok);
    assert_eq!(lines.next().unwrap(), "ready");
    let me = view::process(window.0.id()).unwrap();
    let sid = format!("agy:cli:{}:{}:{ROOT}", view::seconds(me.born), me.pid);
    assert!(SHADOW
        .set(Shadow {
            case: ShadowCase::Pretool,
            home: home.clone(),
            pid: me.pid,
            born: me.born,
            service: service.0.id(),
            addr,
            windows: AtomicUsize::new(1),
            barrier: Barrier::new(2),
            pause: AtomicBool::new(false)
        })
        .is_ok());
    // 看板的首次验签会异步执行，与普通影子流程一样等到当前帧确实可读。
    let wait = Instant::now();
    while let Err(reason) = statusline::diagnose_live_view(
        &hook_listener::default_events_dir(),
        me.pid,
        view::seconds(me.born),
    ) {
        assert!(
            wait.elapsed() < Duration::from_secs(3),
            "live window {reason:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!st.store.with(|c| setup::dev_authorized(
        c,
        &ledger::device_key(&device),
        &host,
        &sid
    )));
    if case == "reject" {
        approval_setup::confirm(revision.clone()).await.unwrap();
    }
    let _worker = listener.start_bound(st.clone()).await.unwrap().unwrap();
    if case == "pc_default" {
        let path = format!("antigravity/view?expected_host_id={host}&session_id={sid}");
        for enabled in [false, true] {
            if enabled {
                commands::set_antigravity_dev_test(true, sid.clone(), Some(device.clone()), None)
                    .await
                    .unwrap();
            }
            let (code, v) = pc_http(&app, &path, cookie, None).await;
            assert_eq!(code, 200);
            assert!(
                v["pending"].is_null()
                    && v["preToolFile"].is_null()
                    && !v["allowed"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|op| op == "approve" || op == "reject")
            );
            assert!(approval_setup::subscribe().borrow().is_none());
            assert_eq!(fs::read(&config_path).unwrap(), before);
            assert_eq!(
                DB.lock()
                    .unwrap()
                    .query_row("SELECT count(*) FROM agy_actions", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
        return;
    }
    if case != "reject" {
        approval_setup::confirm(revision.clone()).await.unwrap();
    }
    if case.starts_with("plugin") {
        fs::write(home.join("inventory"), &case).unwrap();
    }
    if case == "service" {
        lines = service_lines;
    }
    let mut signal = || {
        if case == "service" {
            service.0.stdin.as_mut().unwrap().write_all(b"x").unwrap()
        } else {
            window.0.stdin.as_mut().unwrap().write_all(b"x").unwrap()
        }
    };
    let hub = &listener.0.pretool;
    let pc_path = format!("antigravity/view?expected_host_id={host}&session_id={sid}");
    if case.starts_with("pc_") {
        let (code, empty) = pc_http(&app, &pc_path, cookie, None).await;
        assert_eq!(code, 200);
        assert!(empty["pending"].is_null());
    }
    let start = Instant::now();
    signal();
    assert_eq!(lines.next().unwrap(), "started");
    if matches!(
        case.as_str(),
        "wrong_step"
            | "wrong_args"
            | "wrong_kind"
            | "completed"
            | "wrong_id"
            | "missing_step"
            | "old_service"
            | "missing_plan"
            | "plugins"
            | "plugin_error"
            | "plugin_timeout"
    ) {
        assert_eq!(lines.next().unwrap(), "default");
        tokio::time::timeout(Duration::from_secs(1), async {
            while !BLOCKED.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("specific refusal");
        let expected = match case.as_str() {
            "old_service" => "approval_test_restart_required",
            "missing_step" | "missing_plan" | "wrong_kind" => "approval_record_missing",
            _ => "pre_tool_use_not_waiting",
        };
        assert_eq!(hub.review(&device, &host, &sid).await.err(), Some(expected));
        if matches!(
            case.as_str(),
            "old_service" | "missing_plan" | "missing_step"
        ) {
            let (status, blocked) = pc_http(&app, &pc_path, cookie, None).await;
            assert_eq!(status, 200);
            assert_eq!(blocked["preToolReason"], expected);
            assert!(blocked["pending"].is_null() && blocked["preToolFile"].is_null());
        }
        for (d, h, s) in [
            ("other", host.as_str(), sid.as_str()),
            (device.as_str(), "other", sid.as_str()),
            (device.as_str(), host.as_str(), "other"),
        ] {
            assert_eq!(
                hub.review(d, h, s).await.err(),
                Some("pre_tool_use_not_waiting")
            );
        }
        if case == "missing_step" {
            assert_eq!(
                crate::database::dao::board_hidden::board_hidden_hide(&sid),
                1
            );
            assert_eq!(
                hub.review(&device, &host, &sid).await.err(),
                Some("pre_tool_use_not_waiting")
            );
        }
        if case == "missing_plan" {
            FAULT.store(7, Ordering::SeqCst);
            assert_eq!(
                hub.review(&device, &host, &sid).await.err(),
                Some("pre_tool_use_not_waiting")
            );
        }
        if case == "old_service" {
            approval_setup::clear(&revision).unwrap();
            assert_eq!(
                hub.review(&device, &host, &sid).await.err(),
                Some("pre_tool_use_not_waiting")
            );
            let new = approval_setup::enable(device.clone(), file)
                .await
                .unwrap()
                .revision
                .unwrap();
            approval_setup::confirm(new.clone()).await.unwrap();
            assert_eq!(
                hub.review(&device, &host, &sid).await.err(),
                Some("pre_tool_use_not_waiting")
            );
            approval_setup::clear(&new).unwrap();
            return;
        }
    } else {
        use super::super::antigravity_control::pretool::Click;
        use crate::services::antigravity_control::{
            approval_bridge::Delivery, approval_contract::Choice,
        };
        let review = loop {
            match hub.review(&device, &host, &sid).await {
                Ok(r) => break r,
                Err("pre_tool_use_not_waiting")
                    if start.elapsed() < Duration::from_secs(12)
                        && !BLOCKED.load(Ordering::Acquire) =>
                {
                    tokio::time::sleep(Duration::from_millis(40)).await
                }
                Err(reason) => panic!("missing offer: {reason}"),
            }
        };
        assert_eq!(
            serde_json::to_value(&review.file).unwrap(),
            json!({"fileName":"demo.txt","startLine":1,"endLine":2,"byteOffset":null})
        );
        assert!(review.approve && review.reject);
        assert!(hub.review("wrong", &host, &sid).await.is_err());
        assert!(hub.review(&device, "wrong", &sid).await.is_err());
        assert!(hub.review(&device, &host, "wrong").await.is_err());
        if let Some(mut browser) = browser.take() {
            browser.exercise(&sid).await;
            let kind = browser_kind().unwrap();
            assert_eq!(
                lines.next().unwrap(),
                if kind == "approve" {
                    "approved"
                } else {
                    "rejected"
                }
            );
            let count:i64=DB.lock().unwrap().query_row("SELECT count(*) FROM agy_actions WHERE kind=?1 AND phase='accepted' AND reason='approvalForwarded' AND native_ref IS NULL",[kind],|r|r.get(0)).unwrap();
            assert_eq!(count, 1);
            assert!(hub.review(&device, &host, &sid).await.is_err());
            approval_setup::clear(&revision).unwrap();
            return;
        }
        if case.starts_with("pc_") {
            let old = get(&app, &pc_path, cookie).await;
            assert!(old["pending"].is_null());
            let (code, v) = pc_http(&app, &pc_path, cookie, None).await;
            assert_eq!(code, 200);
            let p = &v["pending"];
            assert_eq!(p["type"], "preToolReadFile");
            assert!(v["preToolRemainingMs"]
                .as_u64()
                .is_some_and(|ttl| ttl > 0 && ttl <= 90000));
            assert!(
                v["preToolRemainingMs"].as_u64().unwrap()
                    <= review
                        .expires_at
                        .saturating_duration_since(start)
                        .as_millis() as u64
            );
            assert_eq!(
                v["preToolFile"],
                serde_json::to_value(&review.file).unwrap()
            );
            assert_eq!(v["allowed"], json!(["approve", "reject"]));
            assert_eq!(v["operationStatus"]["approve"]["availability"], "ready");
            assert!(!v.to_string().contains(home.to_str().unwrap()));
            let body = |kind: &str, action: &str| json!({"kind":kind,"actionId":action,"expectedHostId":host,"sessionId":sid,"binding":v["binding"],"turn":p["turn"],"id":p["id"],"revision":p["revision"]});
            let approve = body("approve", "one");
            let reject = body("reject", "two");
            let post = |b| pc_http(&app, "antigravity/actions", cookie, Some(b));
            let legacy = request(
                &app,
                "antigravity/actions",
                cookie,
                Some(body("approve", "old")),
            )
            .await;
            assert!(!legacy.status().is_success());
            if case == "pc_http_loss" {
                let mut req = Box::pin(post(approve));
                tokio::select! {
                    result=&mut req=>panic!("premature response {}",result.0),
                    reached=tokio::time::timeout(Duration::from_secs(15),AT_GATE.notified())=>reached.unwrap()
                }
                drop(req);
                let receipt = format!(
                    "antigravity/receipt?expected_host_id={host}&session_id={sid}&action_id=one"
                );
                assert_eq!(get(&app, &receipt, cookie).await["state"], "checking");
                RESUME.notify_one();
                await_settlement().await;
                assert_eq!(lines.next().unwrap(), "approved");
                assert_eq!(get(&app, &receipt, cookie).await["state"], "accepted");
                assert_action("accepted", "approvalForwarded", 1);
                approval_setup::clear(&revision).unwrap();
                return;
            }
            if case == "pc_race" {
                let pin = pin::generate_pin();
                pin::set_pin(&pin);
                let r = pc_http_pair(&app, &pin).await;
                assert!(r != cookie, "第二设备必须独立配对");
                let (code, b) = pc_http(&app, &pc_path, &r, None).await;
                assert_eq!(code, 200);
                assert!(b["pending"].is_null() && b["preToolFile"].is_null());
                assert_ne!(
                    pc_http(&app, "antigravity/actions", &r, Some(reject.clone()))
                        .await
                        .0,
                    200
                );
            }
            if case == "pc_revoke" {
                approval_setup::clear(&revision).unwrap();
            }
            if case == "pc_completed" {
                let db = rusqlite::Connection::open(
                    home.join(format!(".gemini/antigravity-cli/conversations/{ROOT}.db")),
                )
                .unwrap();
                db.execute("UPDATE steps SET status=3 WHERE idx=2", [])
                    .unwrap();
            }
            if case == "pc_expire" {
                tokio::time::sleep_until(review.expires_at.into()).await;
            }
            if matches!(case.as_str(), "pc_revoke" | "pc_completed" | "pc_expire") {
                assert_ne!(post(approve).await.0, 200);
                assert_eq!(lines.next().unwrap(), "default");
                if case != "pc_revoke" {
                    approval_setup::clear(&revision).unwrap();
                }
                return;
            }
            let mut forged = body("approve", "forged");
            forged["revision"] = json!("wrong");
            assert_ne!(post(forged).await.0, 200);
            let (sent, reply) = if case == "pc_race" {
                let (a, b) = tokio::join!(post(approve.clone()), post(reject.clone()));
                assert_ne!(a.0 == 200, b.0 == 200);
                if a.0 == 200 {
                    (approve, a)
                } else {
                    (reject, b)
                }
            } else if case == "pc_reject" {
                (reject.clone(), post(reject).await)
            } else {
                (approve.clone(), post(approve).await)
            };
            assert_eq!(reply.0, 200);
            assert_eq!(reply.1["state"], "accepted");
            assert_eq!(
                lines.next().unwrap(),
                if sent["kind"] == "approve" {
                    "approved"
                } else {
                    "rejected"
                }
            );
            let receipt = format!(
                "antigravity/receipt?expected_host_id={host}&session_id={sid}&action_id={}",
                sent["actionId"].as_str().unwrap()
            );
            assert_eq!(get(&app, &receipt, cookie).await["state"], "accepted");
            // 工具结果不是本次决定的独立引用，原策略本就能读文件。
            if matches!(case.as_str(), "pc_approve" | "pc_reject") {
                let db = rusqlite::Connection::open(
                    home.join(format!(".gemini/antigravity-cli/conversations/{ROOT}.db")),
                )
                .unwrap();
                db.execute("UPDATE steps SET status=3 WHERE idx=2", [])
                    .unwrap();
                assert_eq!(get(&app, &receipt, cookie).await["state"], "accepted");
            }
            assert_eq!(post(sent.clone()).await, reply);
            let mut flipped = sent;
            flipped["kind"] = json!(if flipped["kind"] == "approve" {
                "reject"
            } else {
                "approve"
            });
            assert_eq!(post(flipped).await.0, 409);
            assert!(pc_http(&app, &pc_path, cookie, None).await.1["pending"].is_null());
            if case == "pc_new_object" {
                signal();
                assert_eq!(lines.next().unwrap(), "second");
                let next = tokio::time::timeout(Duration::from_secs(12), async {
                    loop {
                        if let Ok(next) = hub.review(&device, &host, &sid).await {
                            if next.object != review.object {
                                break next;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                })
                .await
                .unwrap();
                assert_ne!(post(body("reject", "old-card")).await.0, 200);
                let (code, b) = pc_http(&app, &pc_path, cookie, None).await;
                assert_eq!(code, 200);
                assert_eq!(b["pending"]["id"], next.object);
                let new = json!({"kind":"reject","actionId":"new-card","expectedHostId":host,"sessionId":sid,"binding":b["binding"],"turn":b["turn"],"id":b["pending"]["id"],"revision":b["pending"]["revision"]});
                assert_eq!(post(new).await.1["state"], "accepted");
                assert_eq!(lines.next().unwrap(), "rejected");
                assert_eq!(get(&app, &receipt, cookie).await["state"], "accepted");
            }
            approval_setup::clear(&revision).unwrap();
            return;
        }
        let click = |choice| Click {
            review: review.clone(),
            action_id: "one".into(),
            choice,
            request_digest: ledger::digest("request", &["one"]),
            token_digest: ledger::digest("token", &["one"]),
        };
        if case.starts_with("post_") {
            use super::super::antigravity_control::pretool::shadow_read;
            let sent = click(Choice::ApproveOnce);
            let reader = || shadow_read(&st, &listener.0, &device, &host, &sid, &sent).unwrap();
            let mut request =
                Box::pin(hub.decide(&device, &host, &sid, click(Choice::ApproveOnce)));
            tokio::select! {
                result=&mut request=>panic!("premature receipt {result:?}"),
                reached=tokio::time::timeout(Duration::from_secs(15),AT_GATE.notified())=>reached.unwrap()
            }
            let stage = match case.as_str() {
                "post_ack_loss" | "post_restart" => Stage::BeforeSettlement,
                _ => Stage::Registered,
            };
            let controlled = case == "post_new_object";
            tokio::task::spawn_blocking(move || {
                if controlled {
                    check_contention();
                }
                observe_locks(Some(stage), false)
                    .recv_timeout(PROBE_LIMIT)
                    .unwrap();
            })
            .await
            .unwrap();
            stage.assert_waiting();
            assert_eq!(reader(), "checking");
            let mut opposite = click(Choice::RejectOnce);
            opposite.request_digest = ledger::digest("request", &["reject"]);
            assert!(shadow_read(&st, &listener.0, &device, &host, &sid, &opposite).is_err());
            assert_action("dispatching", "", 1);
            let expected = match case.as_str() {
                "post_before_close" => {
                    listener.0.close();
                    assert!(request.await.is_err());
                    assert_eq!(lines.next().unwrap(), "default");
                    ("notSent", "approvalNotSent", 0)
                }
                "post_disconnect" => {
                    signal();
                    assert_eq!(lines.next().unwrap(), "second");
                    assert_eq!(lines.next().unwrap(), "default");
                    RESUME.notify_one();
                    assert_eq!(request.await, Ok(Delivery::NotSent));
                    ("notSent", "approvalNotSent", 0)
                }
                "post_ack_loss" => {
                    assert_eq!(lines.next().unwrap(), "approved");
                    listener.0.close();
                    assert_eq!(request.await, Err("approval_unknown"));
                    ("unknown", "approvalUnknown", 1)
                }
                "post_restart" => {
                    assert_eq!(lines.next().unwrap(), "approved");
                    drop(window);
                    drop(service);
                    std::process::exit(73);
                }
                "post_http_loss" => {
                    drop(request);
                    RESUME.notify_one();
                    await_settlement().await;
                    assert_eq!(lines.next().unwrap(), "approved");
                    ("accepted", "approvalForwarded", 1)
                }
                "post_new_object" => {
                    RESUME.notify_one();
                    await_settlement().await;
                    assert_eq!(lines.next().unwrap(), "approved");
                    signal();
                    assert_eq!(lines.next().unwrap(), "second");
                    let next = tokio::time::timeout(Duration::from_secs(12), async {
                        loop {
                            if let Ok(next) = hub.review(&device, &host, &sid).await {
                                if next.object != review.object {
                                    break next;
                                }
                            }
                            tokio::time::sleep(Duration::from_millis(40)).await;
                        }
                    })
                    .await
                    .unwrap();
                    assert_eq!(request.await, Ok(Delivery::Forwarded));
                    assert_eq!(reader(), "accepted");
                    assert!(hub.decide(&device, &host, &sid, opposite).await.is_err());
                    let mut new = click(Choice::RejectOnce);
                    new.action_id = "two".into();
                    new.review = next;
                    new.request_digest = ledger::digest("request", &["two"]);
                    new.token_digest = ledger::digest("token", &["two"]);
                    assert_eq!(
                        hub.decide(&device, &host, &sid, new).await,
                        Ok(Delivery::Forwarded)
                    );
                    assert_eq!(lines.next().unwrap(), "rejected");
                    assert_eq!(reader(), "accepted");
                    assert_eq!(st.store.with(|c|c.query_row("SELECT count(DISTINCT object_key) FROM agy_decision_locks WHERE phase='accepted'",[],|r|r.get::<_,i64>(0)).unwrap()),2);
                    approval_setup::clear(&revision).unwrap();
                    return;
                }
                _ => unreachable!(),
            };
            await_settlement().await;
            assert_action(expected.0, expected.1, expected.2);
            if !matches!(case.as_str(), "post_before_close" | "post_ack_loss") {
                assert_eq!(reader(), expected.0);
            }
            assert!(hub.decide(&device, &host, &sid, opposite).await.is_err());
            assert!(hub.decide(&device, &host, &sid, sent).await.is_err());
            assert_action(expected.0, expected.1, expected.2);
            approval_setup::clear(&revision).unwrap();
            return;
        }
        match case.as_str() {
            "duplicate" | "disconnect" => {
                signal();
                assert_eq!(lines.next().unwrap(), "second");
            }
            "second_input" => {
                let mut row = formal_input(3, chrono::Utc::now().timestamp_micros() as u64);
                row["conversation_id"] = json!(ROOT);
                let mut file = fs::OpenOptions::new()
                    .append(true)
                    .open(
                        home.join(".gemini/antigravity-cli/brain")
                            .join(ROOT)
                            .join(transcript::LOG),
                    )
                    .unwrap();
                writeln!(file, "{row}").unwrap();
            }
            "mutated_input" => {
                let path = home
                    .join(".gemini/antigravity-cli/brain")
                    .join(ROOT)
                    .join(transcript::LOG);
                let before = fs::read_to_string(&path).unwrap();
                let after = before.replace("probe", "other");
                assert!(before != after);
                fs::write(path, after).unwrap();
            }
            "change_file" => fs::write(home.join("demo.txt"), "changed").unwrap(),
            "close" => listener.0.close(),
            "revoke" => {
                approval_setup::clear(&revision).unwrap();
            }
            "timeout" => {
                let latest = hub.review(&device, &host, &sid).await.unwrap();
                assert_eq!(latest.expires_at, review.expires_at);
                tokio::time::sleep_until(review.expires_at.into()).await;
            }
            _ => (),
        }
        let send = |choice| hub.decide(&device, &host, &sid, click(choice));
        let submitted = matches!(
            case.as_str(),
            "approve" | "reject" | "service" | "duplicate" | "after_consumption"
        );
        if submitted {
            let (first, second) = if case == "reject" {
                (Choice::RejectOnce, Choice::ApproveOnce)
            } else {
                (Choice::ApproveOnce, Choice::RejectOnce)
            };
            let (a, b) = tokio::join!(biased;send(first),send(second));
            assert_eq!(a, Ok(Delivery::Forwarded));
            assert!(b.is_err());
            assert_eq!(
                lines.next().unwrap(),
                if case == "reject" {
                    "rejected"
                } else {
                    "approved"
                }
            );
            assert!(send(first).await.is_err());
            if case == "after_consumption" {
                signal();
                assert_eq!(lines.next().unwrap(), "second");
                assert!(hub.review(&device, &host, &sid).await.is_err());
            }
        } else {
            if case.starts_with("during_") {
                let alternate = TcpListener::bind("127.0.0.1:0").unwrap();
                fs::write(
                    home.join("alternate"),
                    alternate.local_addr().unwrap().to_string(),
                )
                .unwrap();
                shadow().pause.store(true, Ordering::SeqCst);
                let barrier = async {
                    tokio::task::spawn_blocking(|| {
                        shadow().barrier.wait();
                        observe_locks(None, false)
                            .recv_timeout(PROBE_LIMIT)
                            .unwrap();
                    })
                    .await
                    .unwrap();
                    match case.as_str() {
                        "during_revoke" => {
                            approval_setup::clear(&revision).unwrap();
                        }
                        "during_hidden" => {
                            assert_eq!(
                                crate::database::dao::board_hidden::board_hidden_hide(&sid),
                                1
                            );
                        }
                        "during_service_change" => FAULT.store(21, Ordering::SeqCst),
                        _ => unreachable!(),
                    }
                    tokio::task::spawn_blocking(|| shadow().barrier.wait())
                        .await
                        .unwrap();
                };
                let (result, _) = tokio::join!(send(Choice::ApproveOnce), barrier);
                assert!(result.is_err());
            } else {
                assert!(send(Choice::ApproveOnce).await.is_err());
            }
            assert_eq!(lines.next().unwrap(), "default");
            if case != "timeout" {
                assert!(start.elapsed() < Duration::from_secs(30));
            }
        }
    }
    let wins = matches!(
        case.as_str(),
        "approve" | "reject" | "service" | "duplicate" | "after_consumption"
    ) as i64;
    st.store.with(|c|{
        for sql in ["SELECT count(*) FROM agy_actions","SELECT count(*) FROM agy_actions WHERE phase='accepted' AND reason='approvalForwarded' AND native_ref IS NULL","SELECT count(*) FROM agy_decision_locks","SELECT count(*) FROM agy_http_actions"] {
            assert_eq!(c.query_row(sql,[],|r|r.get::<_,i64>(0)).unwrap(),wins);
        }
    });
    if case != "revoke" && case != "during_revoke" {
        approval_setup::clear(&revision).unwrap();
    }
}

const PROBE_LIMIT: Duration = Duration::from_secs(2);

// 独立线程按登记时的顺序同时持有两把锁。超时只判失败，不靠瞬时可得性判成功。
fn observe_locks(stage: Option<Stage>, expect_busy_db: bool) -> mpsc::Receiver<()> {
    let (started, blocked) = mpsc::channel();
    let (done, acquired) = mpsc::channel();
    std::thread::spawn(move || {
        let _gate = transport::LAUNCH_GATE.lock().unwrap();
        if expect_busy_db {
            assert!(matches!(DB.try_lock(), Err(TryLockError::WouldBlock)));
            started.send(()).unwrap();
        }
        let _db = DB.lock().unwrap();
        if let Some(stage) = stage {
            stage.assert_waiting();
        }
        done.send(()).unwrap();
    });
    if expect_busy_db {
        blocked.recv_timeout(PROBE_LIMIT).unwrap();
    }
    acquired
}

// 同一登记等待内对照。后台线程只在收到显式释放信号后结束临界区。
fn check_contention() {
    for held in [false, true] {
        let (ready, occupied) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        std::thread::spawn(move || {
            let _db = DB.lock().unwrap();
            ready.send(()).unwrap();
            resume.recv().unwrap();
        });
        occupied.recv_timeout(PROBE_LIMIT).unwrap();
        let acquired = observe_locks(Some(Stage::Registered), true);
        if held {
            assert_eq!(
                acquired.recv_timeout(PROBE_LIMIT),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            Stage::Registered.assert_waiting();
            eprintln!("AP05 registered: sustained DB contention detected");
        }
        release.send(()).unwrap();
        acquired.recv_timeout(PROBE_LIMIT).unwrap();
        Stage::Registered.assert_waiting();
        eprintln!("AP05 registered: acquired launch gate + DB after release (held={held})");
    }
}

// 只暂停已登记的本次隔离业务动作，不修改传输、选择或收到的原生回执。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Registered,
    BeforeSettlement,
}
static WAITING: std::sync::Mutex<Option<Stage>> = std::sync::Mutex::new(None);
impl Stage {
    fn assert_waiting(self) {
        assert_eq!(*WAITING.lock().unwrap(), Some(self));
    }
}
struct Waiting;
impl Drop for Waiting {
    fn drop(&mut self) {
        *WAITING.lock().unwrap() = None;
    }
}
static AT_GATE: tokio::sync::Notify = tokio::sync::Notify::const_new();
static RESUME: tokio::sync::Notify = tokio::sync::Notify::const_new();
static PAUSED: AtomicBool = AtomicBool::new(false);
async fn pause_once(stage: Stage) {
    if !PAUSED.swap(true, Ordering::AcqRel) {
        *WAITING.lock().unwrap() = Some(stage);
        let _waiting = Waiting;
        AT_GATE.notify_one();
        RESUME.notified().await;
    }
}
pub(crate) async fn registered() {
    if active()
        && matches!(
            env::var("PB_CASE").as_deref(),
            Ok("pc_http_loss"
                | "post_before_close"
                | "post_disconnect"
                | "post_http_loss"
                | "post_new_object")
        )
    {
        pause_once(Stage::Registered).await;
    }
}
pub(crate) async fn before_settlement() {
    if active()
        && matches!(
            env::var("PB_CASE").as_deref(),
            Ok("post_ack_loss" | "post_restart")
        )
    {
        pause_once(Stage::BeforeSettlement).await;
    }
}
async fn await_settlement() {
    tokio::time::timeout(Duration::from_secs(4), async {
        while DB
            .lock()
            .unwrap()
            .query_row(
                "SELECT phase FROM agy_actions WHERE action='one'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
            == "dispatching"
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
fn assert_action(phase: &str, reason: &str, locks: i64) {
    let conn = DB.lock().unwrap();
    let count = |sql| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT count(*) FROM agy_actions"), 1);
    assert_eq!(count("SELECT count(*) FROM agy_http_actions"), 1);
    let row:(String,String)=conn.query_row("SELECT phase,coalesce(reason,'') FROM agy_actions WHERE kind='approve' AND action='one' AND native_ref IS NULL",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!(row, (phase.into(), reason.into()));
    assert_eq!(count("SELECT count(*) FROM agy_decision_locks"), locks);
    assert_eq!(
        conn.query_row(
            "SELECT count(*) FROM agy_decision_locks WHERE phase=?1 AND action='one'",
            [phase],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        locks
    );
}
