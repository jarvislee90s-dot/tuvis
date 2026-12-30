//! 同树真实监听及原窗联验。实机只准从预检过的独立临时根精确运行。
use serde_json::{json, Value};

#[derive(Clone, Copy)]
struct ListenerProof {
    reserved: u64,
    published: u64,
    bridge: u64,
    consumer: Option<u64>,
    bound: u16,
    reached: u16,
}

impl ListenerProof {
    fn valid(self) -> bool {
        self.reserved != 0
            && self.reserved == self.published
            && self.bridge == self.published
            && self.consumer == Some(self.published)
            && self.bound != 0
            && self.reached == self.bound
    }
}

fn only_window<'a>(data: &'a Value, sid: &str) -> Option<&'a str> {
    let [row] = data["sessions"].as_array()?.as_slice() else {
        return None;
    };
    if row["id"] != sid {
        return None;
    }
    row["windowIdentity"]
        .as_str()
        .filter(|w| !w.trim().is_empty())
}

fn denial(status: u16, value: &Value, code: &str) -> bool {
    status == 403 && value["error"] == code && !code.is_empty()
}

#[test]
fn r3_product_evidence_listener() {
    let ok = ListenerProof {
        reserved: 3,
        published: 3,
        bridge: 3,
        consumer: Some(3),
        bound: 2000,
        reached: 2000,
    };
    assert!(ok.valid());
    for bad in [
        ListenerProof { published: 0, ..ok },
        ListenerProof { bridge: 2, ..ok },
        ListenerProof {
            consumer: Some(0),
            ..ok
        },
        ListenerProof {
            consumer: None,
            ..ok
        },
        ListenerProof {
            reached: 2001,
            ..ok
        },
        ListenerProof {
            bound: 0,
            reached: 0,
            ..ok
        },
    ] {
        assert!(!bad.valid());
    }
}

#[test]
fn r3_product_evidence_rows() {
    let row = json!({"id":"s","windowIdentity":"w"});
    assert_eq!(only_window(&json!({"sessions":[row]}), "s"), Some("w"));
    for rows in [
        json!([]),
        json!([{"id":"s"}]),
        json!([{"id":"s","windowIdentity":""}]),
        json!([row, row]),
    ] {
        assert!(only_window(&json!({"sessions":rows}), "s").is_none());
    }
}

#[test]
fn r3_product_evidence_denial() {
    let v = json!({"error":"EXPECTED"});
    assert!(denial(403, &v, "EXPECTED"));
    assert!(!denial(403, &v, "DIFFERENT"));
    assert!(!denial(404, &v, "EXPECTED"));
}

use super::{pairing, pin, server};
use crate::services::opencode_native::{actions::client_message_id_of, process_creation};
use reqwest::{Client, Response};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        Arc,
    },
    time::Duration,
};
use tokio::time::{sleep, timeout};

struct Phone {
    client: Client,
    base: String,
    cookie: String,
}

async fn checked(request: reqwest::RequestBuilder, expected: u16) -> Response {
    let res = request.send().await.ok().expect("HTTP transport");
    assert_eq!(res.status().as_u16(), expected, "unexpected HTTP status");
    res
}

async fn json_body(res: Response) -> Value {
    res.json().await.ok().expect("JSON response")
}

impl Phone {
    fn new(port: u16) -> Self {
        Self {
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(25))
                .build()
                .unwrap(),
            base: format!("http://127.0.0.1:{port}/m"),
            cookie: String::new(),
        }
    }

    fn api(&self, path: &str) -> String {
        format!("{}/api/v1/{path}", self.base)
    }

    async fn get(&self, path: &str) -> Value {
        json_body(
            checked(
                self.client
                    .get(self.api(path))
                    .header("cookie", &self.cookie),
                200,
            )
            .await,
        )
        .await
    }

    async fn assets(&self) -> u16 {
        let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dist-mobile");
        let html = std::fs::read_to_string(dist.join("mobile.html")).unwrap();
        let res = checked(self.client.get(&self.base), 200).await;
        let peer = res.remote_addr().expect("listener address");
        assert!(peer.ip().is_loopback());
        assert!(res.headers()["x-tuvis-reach"] == "board-1");
        assert!(res.headers()["content-type"] == "text/html; charset=utf-8");
        assert!(res.bytes().await.ok().unwrap() == html.as_bytes());
        let mut types = [0, 0];
        for asset in html.split('"').filter_map(|s| s.strip_prefix("/m/assets/")) {
            assert!(!asset.contains('/') && !asset.contains(".."));
            let (kind, mime) = if asset.ends_with(".js") {
                (0, "text/javascript")
            } else if asset.ends_with(".css") {
                (1, "text/css")
            } else {
                continue;
            };
            let res = checked(
                self.client.get(format!("{}/assets/{asset}", self.base)),
                200,
            )
            .await;
            assert!(res.headers()["content-type"] == mime);
            let expected = std::fs::read(dist.join("assets").join(asset)).unwrap();
            assert!(!expected.is_empty() && res.bytes().await.ok().unwrap() == expected);
            types[kind] += 1;
        }
        assert!(types.iter().all(|count| *count > 0));
        peer.port()
    }

    async fn pair(&mut self, state: &server::RemoteState) {
        assert_eq!(state.store.with(pairing::device_count), 0);
        let pin = pin::generate_pin();
        assert!(super::remote_set_pin(pin.clone()).is_ok());
        let denied = checked(self.client.get(self.api("host")), 403).await;
        assert!(denied.bytes().await.ok().unwrap().is_empty());
        let status = checked(self.client.get(self.api("pair/status")), 403).await;
        assert!(denial(
            status.status().as_u16(),
            &json_body(status).await,
            "pairing_invalid"
        ));
        let pair = checked(
            self.client
                .post(self.api("pair/pin"))
                .json(&json!({"pin":pin,"name":"R3 isolated"})),
            200,
        )
        .await;
        self.cookie = pair.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        assert!(json_body(pair).await["ok"] == true);
        assert_eq!(state.store.with(pairing::device_count), 1);
        let status = self.get("pair/status").await;
        assert!(status["paired"] == true && status["approved"] == true);
    }

    async fn first_event(&self) -> Value {
        let mut res = checked(
            self.client
                .get(self.api("events"))
                .header("cookie", &self.cookie),
            200,
        )
        .await;
        assert!(res.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream"));
        let mut data = Vec::new();
        while let Some(chunk) = res.chunk().await.ok().unwrap() {
            data.extend_from_slice(&chunk);
            assert!(data.len() < 1024 * 1024);
            if let Some(end) = data.windows(2).position(|w| w == b"\n\n") {
                let frame = std::str::from_utf8(&data[..end]).ok().unwrap();
                assert!(frame.lines().any(|line| line == "event: snapshot"));
                let payload = frame
                    .lines()
                    .find_map(|s| s.strip_prefix("data:"))
                    .expect("first SSE frame");
                return serde_json::from_str(payload).ok().expect("snapshot JSON");
            }
        }
        panic!("missing initial SSE frame")
    }

    async fn action(&self, wid: &str, body: &Value, view: &Value) -> Value {
        json_body(checked(self.action_request(wid, body, view), 200).await).await
    }

    fn action_request(&self, wid: &str, body: &Value, view: &Value) -> reqwest::RequestBuilder {
        self.client
            .post(self.api("opencode/actions"))
            .query(&[("windowIdentity", wid)])
            .header("cookie", &self.cookie)
            .header(
                "x-opencode-capability-revision",
                view["capabilityRevision"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap(),
            )
            .json(body)
    }
}

struct Listener {
    state: Arc<server::RemoteState>,
    task: tokio::task::JoinHandle<()>,
    token: u64,
    published: Arc<AtomicU64>,
    bridge: Arc<AtomicU64>,
    port: u16,
}

impl Listener {
    fn start(state: Arc<server::RemoteState>) -> Self {
        let supported = super::production_start_bridge_supported();
        assert!(supported, "production bridge unsupported");
        Self::with_support(state, supported)
    }
    fn with_support(state: Arc<server::RemoteState>, supported: bool) -> Self {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Self::at_port(state, supported, port)
    }

    fn at_port(state: Arc<server::RemoteState>, supported: bool, port: u16) -> Self {
        let hub = state.opencode_native.clone();
        assert!(hub.bridge_runtime().is_none() && hub.windows_bound_ready().is_none());
        let token = hub.reserve_http_bound_token();
        let published = Arc::new(AtomicU64::new(0));
        let bridge = Arc::new(AtomicU64::new(0));
        let owner = bridge.clone();
        let observed = published.clone();
        let task = tokio::spawn(Box::pin(super::run_server_task_with_revision(
            "127.0.0.1".into(),
            port,
            hub.clone(),
            state.clone(),
            supported,
            move |bound, epoch| {
                Box::pin(async move {
                    assert!(
                        bound != 0
                            && bound == token
                            && observed.load(SeqCst) == bound
                            && epoch == hub.bridge_epoch()
                    );
                    if !supported {
                        owner.store(bound, SeqCst);
                        return Err("unexpected bridge attempt".into());
                    }
                    hub.start_production_bridge_for_listener(bound, epoch)
                        .await?;
                    owner.store(bound, SeqCst);
                    Ok(())
                })
            },
            |_| {},
            Arc::new(|_| {}),
            |_| panic!("listener failed"),
            Arc::new(AtomicBool::new(false)),
            published.clone(),
            Arc::new(AtomicU64::new(token)),
            0,
            None,
        )));
        Self {
            state,
            task,
            token,
            published,
            bridge,
            port,
        }
    }

    async fn ready(&self) -> Phone {
        let hub = &self.state.opencode_native;
        timeout(Duration::from_secs(10), async {
            while hub.windows_bound_ready() != Some(self.token) || self.bridge.load(SeqCst) == 0 {
                assert!(!self.task.is_finished());
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("listener or production bridge unavailable");
        let phone = Phone::new(self.port);
        let reached = phone.assets().await;
        assert!(ListenerProof {
            reserved: self.token,
            published: self.published.load(SeqCst),
            bridge: self.bridge.load(SeqCst),
            consumer: hub.windows_bound_ready(),
            bound: self.port,
            reached
        }
        .valid());
        assert!(hub.bridge_diagnostics().await.0.is_some());
        phone
    }

    async fn stop(mut self) {
        self.pause().await;
    }

    async fn pause(&mut self) -> super::BridgeStop {
        let hub = &self.state.opencode_native;
        let socket = hub.bridge_runtime().map(|v| v.socket_path().to_owned());
        let stop = super::pause_macos_listener(hub, self.token);
        self.task.abort();
        let _ = (&mut self.task).await;
        assert!(stop.clone().run().await.is_ok());
        assert!(hub.windows_bound_ready().is_none() && hub.bridge_runtime().is_none());
        assert!(socket.is_none_or(|p| !p.exists()));
        assert_eq!(self.published.load(SeqCst), 0);
        assert!(std::net::TcpStream::connect(("127.0.0.1", self.port)).is_err());
        stop
    }
}

fn preflight() -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    let env_path =
        |key: &str| PathBuf::from(std::env::var_os(key).expect("missing isolated environment"));
    let root = env_path("R3_LIVE_ROOT");
    assert!(
        root.parent() == Some(Path::new("/private/tmp"))
            && root
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("r3oc.")
    );
    assert!(root.canonicalize().unwrap() == root && root.metadata().unwrap().mode() & 0o077 == 0);
    assert!(root.metadata().unwrap().uid() == unsafe { libc::getuid() });
    assert!(std::fs::read(root.join(".r3-owner")).unwrap() == b"isolated-r3-only\n");
    assert!(std::env::current_dir().unwrap() == root.join("p"));
    for (key, dir) in [
        ("HOME", "h"),
        ("TUVIS_HOME", "h/.tuvis"),
        ("TMPDIR", "t"),
        ("TMUX_TMPDIR", "t"),
        ("XDG_CONFIG_HOME", "h/.config"),
        ("XDG_CACHE_HOME", "h/.cache"),
        ("XDG_DATA_HOME", "h/.local/share"),
        ("XDG_STATE_HOME", "h/.local/state"),
    ] {
        assert!(env_path(key).canonicalize().unwrap() == root.join(dir));
    }
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
    ] {
        assert!(std::env::var(key).as_deref() == Ok("http://127.0.0.1:1"));
    }
    for key in [
        "OPENCODE_DISABLE_AUTOUPDATE",
        "OPENCODE_DISABLE_MODELS_FETCH",
    ] {
        assert!(std::env::var(key).as_deref() == Ok("1"));
    }
    assert!(dirs::home_dir() == Some(root.join("h")));
    assert!(std::fs::read_dir(root.join("h/.tuvis"))
        .unwrap()
        .next()
        .is_none());
    assert!(!root.join("h/.local/state/opencode/service.json").exists());
    let bin = env_path("OPENCODE_BINARY");
    assert!(
        bin == env_path("OPENCODE_BIN") && root.join("bin/opencode").canonicalize().unwrap() == bin
    );
    root
}

async fn initialize(root: &Path) -> Arc<server::RemoteState> {
    *crate::adapter::R3_SCAN_PIDS.lock().unwrap() = Some(vec![]);
    crate::database::init();
    use crate::database::dao::agent_tool;
    for (id, _) in crate::adapter::all_adapters_with_ids() {
        agent_tool::set_tool_enabled(id, id == "opencode");
    }
    assert!(agent_tool::enabled_tool_ids() == ["opencode"]);
    assert!(
        super::opencode_binary(&root.join("h"))
            .unwrap()
            .canonicalize()
            .unwrap()
            == root.join("bin/opencode").canonicalize().unwrap()
    );
    let status = crate::commands::settings::opencode_remote_set_enabled(true)
        .await
        .ok()
        .expect("enable");
    let v = serde_json::to_value(status).unwrap();
    assert!(v["enabled"] == true && v["issues"] == json!([]));
    assert!(v["observer"] == "current" || v["observer"]["status"] == "current");
    assert!(v["bridge"]["install"]["integrity"] == "current");
    super::state_for_test()
}

fn installation_observation(report: &Value) -> Option<&'static str> {
    match (
        report["installCollected"].as_u64(),
        report["installUncollected"].as_u64(),
        report["installObservation"].as_str(),
    ) {
        (Some(1), Some(0), Some("registration_observed")) => Some("registration_observed"),
        (Some(0), Some(0), Some("registration_not_observed")) => Some("registration_not_observed"),
        _ => None,
    }
}

#[test]
fn r3_product_evidence_install_observation() {
    let mut report = json!({"installCollected":0,"installUncollected":0});
    assert!(installation_observation(&report).is_none());
    report["installObservation"] = json!("registration_not_observed");
    assert_eq!(
        installation_observation(&report),
        Some("registration_not_observed")
    );
    report["installCollected"] = json!(1);
    assert!(installation_observation(&report).is_none());
    report["installObservation"] = json!("registration_observed");
    assert_eq!(
        installation_observation(&report),
        Some("registration_observed")
    );
    report["installUncollected"] = json!(1);
    assert!(installation_observation(&report).is_none());
}

struct Host {
    install_collected: Option<u64>,
    install_observation: Option<&'static str>,
    child: std::process::Child,
    lines: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
}
impl Host {
    fn launch() -> Self {
        use std::{
            io::BufRead,
            process::{Command, Stdio},
        };
        let mut child = Command::new("/usr/bin/python3")
            .args(["-I", "-B", "-u"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode_r3/host.py"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            lines,
            install_collected: None,
            install_observation: None,
        }
    }
    fn exchange(&mut self, cmd: &str) -> Value {
        use std::io::Write;
        if !cmd.is_empty() {
            writeln!(self.child.stdin.as_mut().unwrap(), "{cmd}").unwrap();
        }
        let line = self.lines.next().expect("fixture ended").unwrap();
        let v: Value = serde_json::from_str(&line).ok().expect("fixture frame");
        assert!(
            v.get("errorLine").is_none(),
            "fixture failure phase={} cold={:?} at {:?}",
            if cmd.starts_with('{') {
                "delivery"
            } else {
                cmd
            },
            v["cold"].as_bool(),
            v["errorLine"].as_u64()
        );
        v
    }
    fn finish(&mut self) -> Value {
        self.finish_count(2)
    }
    fn finish_count(&mut self, count: u64) -> Value {
        let report = self.exchange("finish");
        self.install_collected = report["installCollected"].as_u64();
        self.install_observation = installation_observation(&report);
        assert!(
            self.install_observation.is_some(),
            "installation cleanup evidence missing"
        );
        assert!(
            report["collected"] == count && report["uncollected"] == 0,
            "fixture cleanup incomplete collected={:?} uncollected={:?} terminalFailures={:?} serviceFailures={:?}",
            report["collected"].as_u64(),
            report["uncollected"].as_u64(),
            report["terminalFailures"].as_u64(),
            report["serviceFailures"].as_u64()
        );
        assert!(self.child.wait().unwrap().success());
        report["collected"].clone()
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let status = self.child.wait();
        let mut installation = (None, None, None);
        let mut collected = None;
        let mut uncollected = None;
        for line in self.lines.by_ref().map_while(Result::ok) {
            if let Ok(row) = serde_json::from_str::<Value>(&line) {
                if row.get("collected").is_some() {
                    installation = (
                        row["installCollected"].as_u64(),
                        row["installUncollected"].as_u64(),
                        installation_observation(&row),
                    );
                    eprintln!(
                        "fixture terminalFailures={:?} serviceFailures={:?}",
                        row["terminalFailures"].as_u64(),
                        row["serviceFailures"].as_u64()
                    );
                    collected = row["collected"].as_u64();
                    uncollected = row["uncollected"].as_u64();
                }
            }
        }
        let success = status.is_ok_and(|s| s.success());
        if !success || collected.is_some() {
            eprintln!("fixture teardown success={success} installation={installation:?} collected={collected:?} uncollected={uncollected:?}");
        }
    }
}

async fn original_window(listener: &Listener, started: &Value, phase: &str) -> String {
    observed_window(listener, started, phase, true).await
}
async fn observed_window(
    listener: &Listener,
    started: &Value,
    phase: &str,
    worker: bool,
) -> String {
    observe_window_until_ready(listener, started, phase, worker, false).await
}

// 恢复种子已识别后每个 Idle 周期仅采样一次，失败不得混入首次识别的 220ms 重试。
async fn observe_window_until_ready(
    listener: &Listener,
    started: &Value,
    phase: &str,
    worker: bool,
    single_sample: bool,
) -> String {
    use crate::{adapter::scan_bus, monitor::opencode_observation as observer};
    let pid = u32::try_from(started["tui"].as_u64().unwrap()).unwrap();
    let svc = u32::try_from(started["service"].as_u64().unwrap()).unwrap();
    let creation = started["creation"].as_u64().unwrap();
    assert!(process_creation(pid) == Some(creation));
    *crate::adapter::R3_SCAN_PIDS.lock().unwrap() = Some(vec![sysinfo::Pid::from_u32(pid)]);
    let hub = &listener.state.opencode_native;
    let mut attempts = 0;
    let mut active = 0;
    let mut peers = 0;
    timeout(Duration::from_secs(18), async {
        loop {
            observer::collect_once().await;
            let snap = tokio::task::spawn_blocking(scan_bus::scan_now_blocking)
                .await
                .unwrap();
            let (diagnostics, ready) = hub.bridge_diagnostics().await;
            attempts += 1;
            active = snap.opencode_windows.active.len();
            peers = diagnostics.as_ref().map_or(0, |d| d.live_peer_count);
            if let (Some(o), [w], Some(b)) = (
                observer::observation_for_pid_for_tests(pid),
                snap.opencode_windows.active.as_slice(),
                diagnostics,
            ) {
                if ready == worker
                    && b.attested
                    && b.peer_pid == Some(svc)
                    && b.live_peer_count == 1
                    && !snap.degraded
                    && !snap.opencode_windows.unstable
                    && snap.data.total_count == 1
                    && w.pid == pid
                    && w.process_creation == creation
                    && o.process_creation == Some(creation)
                    && !w.boot.is_empty()
                    && o.boot_id == w.boot
                    && started["sid"] == w.session_id
                    && !w.identity.is_empty()
                {
                    let desktop = scan_bus::current_snapshot_read();
                    assert_eq!(desktop.version, snap.version);
                    let frozen = serde_json::to_value(desktop).unwrap();
                    assert!(
                        only_window(&frozen["data"], &w.session_id) == Some(w.identity.as_str())
                    );
                    assert!(hub.windows_bound_ready() == worker.then_some(listener.token));
                    return w.identity.clone();
                }
            }
            assert!(
                !single_sample,
                "archive seed lost during a scheduled sample"
            );
            sleep(Duration::from_millis(220)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("window timeout phase={phase} samples={attempts} active={active} peers={peers}")
    })
}

fn stages(view: &Value, sent: bool) {
    assert!(view["attributionTrack"] == "physical_v2");
    let stages = view["connectivityStages"].as_array().expect("stages");
    assert_eq!(stages.len(), 8);
    for (i, s) in stages.iter().enumerate() {
        assert!(s["id"] == format!("S{}", i + 1));
        assert!(
            s["status"] == if i == 7 && !sent { "idle" } else { "ok" },
            "S{} unavailable",
            i + 1
        );
    }
    if sent {
        assert!(stages[7]["reasonCode"] == "confirmed");
    }
    assert!(view["operationDecisions"]["send"]["allowed"] == true);
}

async fn exercise(listener: &Listener, host: &mut Host) -> Value {
    let mut phone = listener.ready().await;
    let started = host.exchange("start");
    let sid = started["sid"].as_str().expect("empty session setup");
    let wid = original_window(listener, &started, "initial").await;
    phone.pair(&listener.state).await;
    let get = phone.get("sessions").await;
    let sse = phone.first_event().await;
    for payload in [&get, &sse] {
        assert!(only_window(payload, sid) == Some(wid.as_str()));
    }
    let query = format!("opencode/view?session_id={sid}&windowIdentity={wid}");
    let view = phone.get(&query).await;
    stages(&view, false);
    let action = "act_r3_plain";
    let mid = client_message_id_of(action);
    let token = view["bindingToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .expect("binding");
    let body = json!({"actionId":action,"sessionId":sid,"bindingToken":token,"operation":{
        "kind":"send","delivery":"queue","text":"R3 synthetic only","clientMessageId":mid,"attachmentPaths":[]
    }});
    let mut current = view;
    let (bridge, consumer) = listener.state.opencode_native.bridge_diagnostics().await;
    let mut report = json!({
        "listener":listener.published.load(SeqCst)==listener.token,
        "bridge":bridge.unwrap().live_peer_count,
        "consumer":consumer,
        "bareWindows":crate::adapter::scan_bus::current_board_snapshot().opencode_windows.active.len(),
        "get":get["sessions"].as_array().unwrap().len(),"sse":sse["sessions"].as_array().unwrap().len(),
        "paired":listener.state.store.with(pairing::device_count)
    });
    for phase in ["sent", "replay"] {
        let receipt = phone.action(&wid, &body, &current).await;
        assert!(
            receipt["state"] == "confirmed" && receipt["nativeId"] == mid,
            "unconfirmed action, stop"
        );
        let proof = host.exchange(phase);
        assert!(proof == json!({"phase":phase,"users":1,"replies":1,"model":1,"otherMessages":0}));
        report[phase] = proof;
        assert!(original_window(listener, &started, phase).await == wid);
        current = phone.get(&query).await;
        stages(&current, true);
    }
    *crate::adapter::R3_SCAN_PIDS.lock().unwrap() = Some(vec![]);
    report["ownedCollected"] = host.finish();
    report["installCollected"] = json!(host.install_collected);
    report["installObservation"] = json!(host.install_observation);
    let revoked = super::remote_revoke_all_devices().ok().unwrap();
    assert_eq!(revoked, 1);
    report["revoked"] = json!(revoked);
    let old = checked(
        phone
            .client
            .get(phone.api("pair/status"))
            .header("cookie", &phone.cookie),
        403,
    )
    .await;
    assert!(denial(
        old.status().as_u16(),
        &json_body(old).await,
        "pairing_invalid"
    ));
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限独占临时根、回环沙箱、审核过的精确单例"]
async fn r3_product_lifecycle_managed_bare() {
    use futures::FutureExt;
    let root = preflight();
    let mut host = Host::launch();
    assert!(host.exchange("")["prepared"] == true);
    let state = Box::pin(initialize(&root)).await;
    let listener = Listener::start(state);
    let result = std::panic::AssertUnwindSafe(Box::pin(exercise(&listener, &mut host)))
        .catch_unwind()
        .await;
    // 失败发生在配对后时，清除本轮唯一设备，并在重抛前完成监听与子进程收尾。
    *crate::adapter::R3_SCAN_PIDS.lock().unwrap() = Some(vec![]);
    let cleanup = if result.is_err() && listener.state.store.with(pairing::device_count) > 0 {
        super::remote_revoke_all_devices().is_ok()
    } else {
        true
    };
    drop(host);
    listener.stop().await;
    assert!(cleanup, "failed to revoke isolated device");
    let mut report = result.unwrap_or_else(|err| std::panic::resume_unwind(err));
    report["replayAdded"] = json!(
        report["replay"]["users"].as_i64().unwrap() - report["sent"]["users"].as_i64().unwrap()
    );
    std::fs::write(root.join(".r3-proof.json"), report.to_string()).unwrap();
}

#[tokio::test]
async fn r3_product_evidence_denied_bridge_never_attempted() {
    let listener = Listener::with_support(server::tests::test_state(), false);
    timeout(Duration::from_secs(5), async {
        while listener.state.opencode_native.windows_bound_ready() != Some(listener.token) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let attempted = listener.bridge.load(SeqCst);
    assert!(listener.state.opencode_native.bridge_runtime().is_none());
    listener.stop().await;
    assert_eq!(attempted, 0);
}
mod boundary;
mod restart;
pub(super) mod windows;

fn install_eof_clean(report: &Value) -> bool {
    report
        == &json!({"installObservation":"registration_observed","installCollected":1,
        "installUncollected":0,"collected":0,"uncollected":0,"terminalFailures":0,"serviceFailures":0})
}

#[test]
fn r3_product_evidence_install_eof_cleanup() {
    let expected = json!({"installObservation":"registration_observed","installCollected":1,
        "installUncollected":0,"collected":0,"uncollected":0,"terminalFailures":0,"serviceFailures":0});
    assert!(install_eof_clean(&expected));
    for key in expected.as_object().unwrap().keys() {
        let mut bad = expected.clone();
        bad.as_object_mut().unwrap().remove(key);
        assert!(!install_eof_clean(&bad));
        bad[key] = if key == "installCollected" {
            json!(0)
        } else {
            json!(1)
        };
        assert!(!install_eof_clean(&bad));
    }
    let mut extra = expected;
    extra["unknown"] = json!(0);
    assert!(!install_eof_clean(&extra));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "仅限隔离安装后关闭父管道，禁止启动正式业务"]
async fn r3_product_lifecycle_install_eof() {
    let root = preflight();
    let mut host = Host::launch();
    assert!(host.exchange("")["prepared"] == true);
    let state = Box::pin(initialize(&root)).await;
    let registration = root.join("h/.local/state/opencode/service.json");
    timeout(Duration::from_secs(10), async {
        while !registration.is_file() {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("no installation service observed");
    drop(host.child.stdin.take());
    let report = host.exchange("");
    assert!(host.child.wait().unwrap().success());
    assert!(install_eof_clean(&report));
    assert_eq!(state.store.with(pairing::device_count), 0);
    assert!(state.opencode_native.bridge_runtime().is_none());
    std::fs::write(root.join(".r3-proof.json"), report.to_string()).unwrap();
}
