//! macOS 影子宿主。只运行本次构建的测试程序，父进程独占两个子进程的等待权。
#![cfg(all(debug_assertions, target_os = "macos"))]

use multi_agents_manager_lib::r6_harness::{run_shadow_case, ShadowCase};
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    net::{SocketAddr, TcpListener},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

#[path = "agy_r6_flow/cuts.rs"]
mod cuts;

#[test]
fn agy_r6_t14_02_cut_points() {
    cuts::run();
}

#[path = "agy_r6_flow/browser.rs"]
mod browser;

#[test]
#[ignore = "仅限本次生产构建、独立影子环境和新浏览器"]
fn agy_r6_t14_00_readiness() {
    browser::readiness();
}

#[test]
#[ignore = "显式浏览器入口，当前仅只读"]
fn agy_r6_browser_session() {
    browser::readiness();
}

#[path = "agy_r6_flow/g1.rs"]
mod g1;

struct Owned(Child);
impl Drop for Owned {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
        }
        self.0.wait().unwrap();
    }
}
fn lines(child: &mut Child) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let pipe = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if let Some((_, stage)) = line.split_once("R6|") {
                if tx.send(stage.to_owned()).is_err() {
                    break;
                }
            }
        }
    });
    rx
}

#[test]
#[ignore = "仅由隔离父进程启动"]
fn shadow_service() {
    assert_eq!(std::env::var("R6_CHILD").as_deref(), Ok("service"));
    let home = std::env::current_dir().unwrap();
    assert!(home
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("agy-r6-"));
    assert_eq!(std::env::var_os("HOME").unwrap(), home.as_os_str());
    let daemon = home.join(".gemini/antigravity-cli/daemon");
    fs::create_dir_all(&daemon).unwrap();
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(daemon.join("cli-server.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let alt = std::env::var_os("R6_ALT").map(|_| {
        let extra = TcpListener::bind("127.0.0.1:0").unwrap();
        fs::write("alternate", extra.local_addr().unwrap().to_string()).unwrap();
        extra
    });
    println!("R6|{}", listener.local_addr().unwrap());
    let _other = std::env::var_os("R6_PAIR").map(|_| listener.accept().unwrap().0);
    let (mut socket, peer) = listener.accept().unwrap();
    assert!(peer.ip().is_loopback());
    if std::env::var("R6_BROWSER").as_deref() == Ok("read-only")
        && std::env::var("R6_CLIENT_CASE").as_deref() == Ok("g1-offline")
    {
        return browser::peer_cycle(listener, socket);
    }
    socket
        .set_read_timeout(Some(Duration::from_secs(
            match std::env::var("R6_CLIENT_CASE").as_deref() {
                Ok("sampling") => 180,
                Ok("late") => 48,
                _ => 20,
            },
        )))
        .unwrap();
    if matches!(
        std::env::var("R6_CLIENT_CASE").as_deref(),
        Ok("before" | "launching" | "running" | "decline" | "disconnect" | "gate-disconnect")
    ) {
        let mut next = listener.accept().unwrap().0;
        let _other_root = home
            .join("cut.drop-proof")
            .is_file()
            .then(|| listener.accept().unwrap());
        let _ = next.read(&mut [0]);
    } else if matches!(
        std::env::var("R6_CLIENT_CASE").as_deref(),
        Ok("same-root" | "other-root" | "gate-same" | "gate-other")
    ) {
        let _b = listener.accept().unwrap();
        let _ = socket.read(&mut [0]);
    } else if std::env::var_os("R6_TWINS").is_some() {
        let _b = listener.accept().unwrap();
        let _d = listener.accept().unwrap();
        let _ = socket.read(&mut [0]);
    } else if let Some(extra) = alt {
        let _second = extra.accept().unwrap();
        let _ = socket.read(&mut [0]);
    } else {
        let _ = socket.read(&mut [0]);
    }
}

#[test]
#[ignore = "仅由隔离父进程启动"]
fn shadow_second_window() {
    assert_eq!(std::env::var("R6_CHILD").as_deref(), Ok("window-b"));
    if std::env::var_os("R6_UNCONNECTED").is_some() {
        println!("R6|independent");
        let _ = std::io::stdin().read(&mut [0]);
        return;
    }
    let addr: SocketAddr = std::env::var("R6_PEER").unwrap().parse().unwrap();
    assert!(addr.ip().is_loopback());
    let mut socket = std::net::TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    println!("R6|joined");
    if std::env::var_os("R6_TWINS").is_some() {
        for root in std::io::stdin().lock().lines().map_while(Result::ok) {
            assert!(matches!(root.as_str(), "window-a" | "window-b"));
            multi_agents_manager_lib::r6_harness::publish_frame(&root, "idle");
            println!("R6|published");
        }
        return;
    }
    let _ = socket.read(&mut [0]);
}

#[test]
#[ignore = "仅由隔离父进程启动"]
fn shadow_case() {
    g1::with_launch_args();
    let case = match std::env::var("R6_CHILD").unwrap().as_str() {
        "f1_hide_meta" => ShadowCase::HideMeta,
        "f1_hide_register" => ShadowCase::HideRegister,
        "f1_hide_launch" => ShadowCase::HideLaunch,
        "f1_hide_view" => ShadowCase::HideView,
        "f1_hide_registered" => ShadowCase::HideRegistered,
        "f1_auto" => ShadowCase::Auto,
        "f1_attach" => ShadowCase::Attach,
        "f1_server" => ShadowCase::Server,
        "f1_agent" => ShadowCase::Agent,
        "f1_server_agent" => ShadowCase::ServerAgent,
        "f1_implicit_agent" => ShadowCase::ImplicitAgent,
        "f1_independent" => ShadowCase::Independent,
        "f1_grant_aba" => ShadowCase::GrantAba,
        "f1_grant_view" => ShadowCase::GrantView,
        "f1_grant_register" => ShadowCase::GrantRegister,
        "f1_grant_launch" => ShadowCase::GrantLaunch,
        "f1_service_errors" => ShadowCase::ServiceErrors,
        "f1_busy_contract" => ShadowCase::BusyContract,
        "f1_busy_turn" => ShadowCase::BusyTurn,
        "peer6" => ShadowCase::Peer6,
        "peer7" => ShadowCase::Peer7,
        "peer8" => ShadowCase::Peer8,
        "peer9" => ShadowCase::Peer9,
        "peer1" => ShadowCase::Peer1,
        "peer2" => ShadowCase::Peer2,
        "peer3" => ShadowCase::Peer3,
        "peer4" => ShadowCase::Peer4,
        "peer5" => ShadowCase::Peer5,
        "explicit_server" => ShadowCase::ExplicitServer,
        "agent_view" => ShadowCase::AgentView,
        "long_quiet" => ShadowCase::LongQuiet,
        "override_config" | "override_profile" | "override_settings" => ShadowCase::Override,
        "two_roots" => ShadowCase::TwoRoots,
        "foreign_owner" => ShadowCase::OtherWindow,
        "delivery_birth" => ShadowCase::DeliveryBirth,
        "partial_scan" => ShadowCase::PartialScan,
        "turn_order" => ShadowCase::TurnOrder,
        "nine_states" => ShadowCase::NineStates,
        "split_ops" => ShadowCase::SplitOps,
        "direct_denial" => ShadowCase::DirectDenial,
        "f2_drift" => ShadowCase::SettingsDrift,
        "f2_app" => ShadowCase::AppHistory,
        "baseline" => ShadowCase::Baseline,
        "watchdog" => ShadowCase::Watchdog,
        "settings" => ShadowCase::Settings,
        "lock_trace" => ShadowCase::LockTrace,
        "post" => ShadowCase::Post,
        "launch" => ShadowCase::Launch,
        "intent" => ShadowCase::Intent,
        "link" => ShadowCase::Link,
        "slow_setup" => ShadowCase::SlowSetup,
        "busy_setup" => ShadowCase::BusySetup,
        "watermark" => ShadowCase::Watermark,
        "t11_real"
        | "t11_t12"
        | "t11_match"
        | "t11_compete"
        | "t11_confirm"
        | "t11_race"
        | "t11_reverse"
        | "t11_legacy"
        | "t11_double"
        | "t11_before"
        | "t11_read"
        | "t11_spawn"
        | "t11_lost"
        | "t11_busy"
        | "t11_revoke"
        | "t11_root"
        | "t11_changed"
        | "t11_generation"
        | "t11_hidden"
        | "t11_limits"
        | "t11_reject"
        | "t11_turn"
        | "t11_retry"
        | "t11_retry_spawn"
        | "t11_follow_fail"
        | "t11_wait_revoke"
        | "t11_devauth"
        | "t11_retry_final"
        | "t11_lock"
        | "t11_wait_timeout"
        | "t11_settle_resume"
        | "t11_launch_fail"
        | "t11_generation_handoff"
        | "t11_stored_fail"
        | "t11_config_drift"
        | "t11_config_drift_write" => ShadowCase::Flow,
        "revoke" => ShadowCase::Revoke,
        _ => panic!("unknown case"),
    };
    run_shadow_case(case);
    if case == ShadowCase::BusySetup {
        verify_probe_timeout();
    }
    println!("R6|completed");
}

// 实际 Tauri 任务仍在等本例 Global 库。只推进 IPC 等待方时钟，验证十秒后许可没有早退。
fn verify_probe_timeout() {
    use multi_agents_manager_lib::{
        commands::antigravity::read_antigravity_dev_test, database::connection::DB,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap();
    let hold = DB.lock().unwrap();
    runtime.block_on(async {
        assert!(matches!(read_antigravity_dev_test().await, Err(e) if e == "probe_timeout"));
        for _ in 0..5 {
            assert!(matches!(read_antigravity_dev_test().await, Err(e) if e == "probe_busy"));
        }
        println!("R6|deadline.bounded");
        tokio::time::resume();
    });
    drop(hold);
    runtime.block_on(async {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match read_antigravity_dev_test().await {
                Ok(value) => {
                    assert!(!value.enabled);
                    println!("R6|deadline.recovered");
                    break;
                }
                Err(e) if e == "probe_busy" && Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                _ => panic!("authorization probe did not recover"),
            }
        }
    });
}

fn run_isolated(case: &str, windows: usize) -> Vec<String> {
    run_checked(case, windows, |_| {})
}
fn run_checked(case: &str, windows: usize, verify: impl FnOnce(&std::path::Path)) -> Vec<String> {
    run_mode(case, windows, "", verify)
}
fn run_mode(
    case: &str,
    windows: usize,
    mode: &str,
    verify: impl FnOnce(&std::path::Path),
) -> Vec<String> {
    let root = tempfile::Builder::new()
        .prefix("agy-r6-")
        .tempdir()
        .unwrap();
    let home = root.path().canonicalize().unwrap().join("home");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("agy");
    fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    // 已归档的测试程序与 helper 一起冻结，避免下次构建覆盖 cargo 的默认输出。
    // 普通 cargo test 仍取同一次构建明确提供的 helper。
    let parent = std::env::current_exe().unwrap();
    let helper = if parent.file_name().unwrap() == "agy_r6_flow" {
        let path = parent.with_file_name("tuvis-hook-listener");
        assert_eq!(path.canonicalize().unwrap(), path);
        path
    } else {
        env!("CARGO_BIN_EXE_tuvis-hook-listener").into()
    };
    fs::copy(helper, bin.join("tuvis-hook-listener")).unwrap();
    let orphaned = mode == "cut-i4";
    let mode = if orphaned {
        assert_eq!(case, "t11_real");
        fs::write(home.join("cut.drop-proof"), []).unwrap();
        "decline"
    } else {
        mode
    };
    let cmd = |test: &str, name: &str| {
        let image =
            if name == "service" && matches!(case, "peer2" | "explicit_server" | "agent_view") {
                let old = bin.join("agy.1700000000000000000.old");
                fs::copy(&exe, &old).unwrap();
                old
            } else {
                exe.clone()
            };
        let mut cmd = Command::new(image);
        cmd.current_dir(&home)
            .args([
                "--exact",
                test,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("HOME", &home)
            .env("TUVIS_HOME", &home)
            .env("USERPROFILE", &home)
            .env("CFFIXED_USER_HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("GEMINI_HOME", home.join(".gemini"))
            .env("ANTIGRAVITY_GEMINI_DIR", home.join(".gemini"))
            .env_remove("ANTIGRAVITY_APP_DATA_DIR")
            .env("R6_CHILD", name)
            .env_remove("R6_RESTART")
            .env("R6_CLIENT_CASE", mode)
            .env("R6_WINDOWS", windows.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        if test == "shadow_case" {
            let args: &[&str] = match case {
                "f1_agent" => &["--", "agentview"],
                "f1_server_agent" => &["--", "--server", "agentview"],
                "f1_server" | "t11_legacy" => &["--", "--server"],
                "f1_independent" => &["--", "--no-server"],
                "agent_view" => &["--", "agentview"],
                "explicit_server" => &["--", "--server"],
                "override_config" => &["--", "--config", "shadow-config"],
                "override_profile" => &["--", "--profile=shadow-profile"],
                "override_settings" => &["--", r#"--settings={"sharedServer":"off"}"#],
                _ => &[],
            };
            cmd.args(args);
        }
        cmd
    };
    // U 早于配置启动、同项目但从未连入本次服务，连状态行帧也没有。
    let _independent = (case == "foreign_owner").then(|| {
        let mut legacy = Owned(
            cmd("shadow_second_window", "window-b")
                .args(["--", "--no-server"])
                .env("R6_UNCONNECTED", "1")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        assert_eq!(
            lines(&mut legacy.0)
                .recv_timeout(Duration::from_secs(10))
                .unwrap(),
            "independent"
        );
        legacy
    });
    let mut service_cmd = cmd("shadow_service", "service");
    if matches!(
        case,
        "two_roots" | "partial_scan" | "foreign_owner" | "delivery_birth" | "t11_compete"
    ) {
        service_cmd.env("R6_TWINS", "1");
    }
    if matches!(case, "peer7" | "f1_service_errors") {
        service_cmd.env("R6_ALT", "1");
    }
    let mut service = Owned(service_cmd.spawn().unwrap());
    // 独立宿主首次启动可能需等待系统校验程序副本。此时尚未启动被测应用，
    // 不计入下方应用的 15 秒总保护与 ready 后 3 秒业务截止。
    let addr: SocketAddr = lines(&mut service.0)
        .recv_timeout(Duration::from_secs(15))
        .expect("影子宿主未在装配时限内报告回环端口")
        .parse()
        .unwrap();
    assert!(addr.ip().is_loopback() && addr.port() != 0);
    let mut child = Owned(
        cmd("shadow_case", case)
            .env("R6_PEER", addr.to_string())
            .env("R6_SERVICE", service.0.id().to_string())
            .spawn()
            .unwrap(),
    );
    fs::write(home.join("application.pid"), child.0.id().to_string()).unwrap();
    let rx = lines(&mut child.0);
    let total = Instant::now()
        + Duration::from_secs(if mode == "sampling" {
            175
        } else if mode == "late" {
            50
        } else {
            15
        });
    let mut step = total;
    let mut stages = Vec::new();
    let mut timed_out = false;
    let mut replacement = None;
    let mut service_replacement = None;
    loop {
        match rx.recv_timeout(step.min(total).saturating_duration_since(Instant::now())) {
            Ok(stage) => {
                if stage == "client.crash" {
                    assert!(matches!(
                        mode,
                        "before" | "launching" | "running" | "decline"
                    ));
                    let c = resource_db(&home);
                    let expected = if mode == "running" {
                        "running"
                    } else {
                        "launching"
                    };
                    let wait = Instant::now() + Duration::from_secs(5);
                    while mode != "before"
                        && (!home
                            .join(if mode == "decline" {
                                "decline.pending"
                            } else {
                                "delivery.started"
                            })
                            .exists()
                            || c.query_row("SELECT phase FROM agy_client_lease", [], |r| {
                                r.get::<_, String>(0)
                            })
                            .unwrap()
                                != expected)
                    {
                        assert!(Instant::now() < wait);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let (consumed, born): (bool, Option<i64>) = c
                        .query_row("SELECT consumed,born FROM agy_client_lease", [], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })
                        .unwrap();
                    assert_eq!(consumed, mode != "before");
                    assert_eq!(born.is_some(), mode == "running");
                    if mode != "before" && mode != "decline" {
                        assert_ne!(
                            fs::read_to_string(home.join("delivery.owner")).unwrap(),
                            child.0.id().to_string()
                        );
                    }
                    child.0.kill().unwrap();
                    child.0.wait().unwrap();
                    assert!(service.0.try_wait().unwrap().is_none());
                    let mut next = Owned(
                        cmd("shadow_case", case)
                            .env("R6_PEER", addr.to_string())
                            .env("R6_SERVICE", service.0.id().to_string())
                            .env("R6_RESTART", "1")
                            .spawn()
                            .unwrap(),
                    );
                    let result = lines(&mut next.0);
                    let end = Instant::now() + Duration::from_secs(15);
                    while let Ok(marker) =
                        result.recv_timeout(end.saturating_duration_since(Instant::now()))
                    {
                        eprintln!("restart.{mode}: {marker}");
                        stages.push(marker);
                        if stages.last().unwrap() == "completed" {
                            break;
                        }
                    }
                    assert!(
                        stages.iter().any(|s| s
                            == if orphaned {
                                "cut.i4.blocked"
                            } else {
                                "restart.both.ready"
                            }),
                        "{mode}: {stages:?}"
                    );
                    if mode != "before" {
                        assert!(stages.iter().any(|s| s == "restart.both.blocked"));
                    }
                    assert!(next.0.wait().unwrap().success());
                    verify(&home);
                    return stages;
                }
                if stage == "service.replace" {
                    assert!(
                        (matches!(case, "t11_generation" | "t11_generation_handoff")
                            || (case == "t11_lost" && mode == "cut-change"))
                            && service_replacement.is_none()
                    );
                    // 旧影子服务真实退出释放同根锁，新服务进程重新取得锁并等待原窗新连接。
                    service.0.kill().unwrap();
                    service.0.wait().unwrap();
                    let mut server = Owned(cmd("shadow_service", "service").spawn().unwrap());
                    let new_addr: SocketAddr = lines(&mut server.0)
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap()
                        .parse()
                        .unwrap();
                    assert!(new_addr.ip().is_loopback());
                    fs::write(
                        home.join("rejoin.tmp"),
                        format!("{} {}\n", server.0.id(), new_addr),
                    )
                    .unwrap();
                    fs::rename(home.join("rejoin.tmp"), home.join("rejoin")).unwrap();
                    service_replacement = Some(server);
                }
                if stage == "peer.replace" {
                    assert!(case == "peer3" && replacement.is_none());
                    // 只有父进程拥有的旧影子服务退出，才把同根服务锁交给替代进程。
                    service.0.kill().unwrap();
                    service.0.wait().unwrap();
                    let mut server = Owned(
                        cmd("shadow_service", "service")
                            .env("R6_PAIR", "1")
                            .spawn()
                            .unwrap(),
                    );
                    let second: SocketAddr = lines(&mut server.0)
                        .recv_timeout(Duration::from_secs(4))
                        .unwrap()
                        .parse()
                        .unwrap();
                    assert!(second.ip().is_loopback());
                    let mut b = Owned(
                        cmd("shadow_second_window", "window-b")
                            .env("R6_PEER", second.to_string())
                            .spawn()
                            .unwrap(),
                    );
                    assert_eq!(
                        lines(&mut b.0)
                            .recv_timeout(Duration::from_secs(4))
                            .unwrap(),
                        "joined"
                    );
                    fs::write(
                        home.join("rejoin.tmp"),
                        format!("{} {} {}", server.0.id(), second, b.0.id()),
                    )
                    .unwrap();
                    fs::rename(home.join("rejoin.tmp"), home.join("rejoin")).unwrap();
                    replacement = Some((server, b));
                }
                if stage == "ready" {
                    step = Instant::now()
                        + if mode == "sampling" {
                            Duration::from_secs(169)
                        } else if mode == "late" {
                            Duration::from_secs(42)
                        } else if case.starts_with("t11_")
                            || case.starts_with("peer")
                            || case.starts_with("f1_")
                            || case.starts_with("f2_")
                            || matches!(
                                case,
                                "nine_states"
                                    | "split_ops"
                                    | "direct_denial"
                                    | "two_roots"
                                    | "partial_scan"
                                    | "foreign_owner"
                                    | "delivery_birth"
                                    | "turn_order"
                            )
                        {
                            Duration::from_secs(12)
                        } else if case == "watchdog" {
                            Duration::from_millis(100)
                        } else {
                            Duration::from_secs(3)
                        };
                }
                eprintln!("{case}.{windows} {stage}");
                stages.push(stage);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }
    if matches!(
        mode,
        "same-root" | "other-root" | "gate-same" | "gate-other"
    ) {
        assert!(stages.iter().any(|s| s == "twin.reaped"), "{stages:?}");
    }
    let has = |stage: &str| stages.iter().any(|s| s == stage);
    assert!(has("global.ready") && has("ready"), "装配失败 {stages:?}");
    if case == "watchdog" {
        assert!(timed_out && !has("completed"));
    } else {
        assert!(
            !timed_out && !has("nested.journal.wait"),
            "锁路径超时或重入 {stages:?}"
        );
        assert!(
            child.0.wait().unwrap().success() && has("completed"),
            "{stages:?}"
        );
    }
    verify(&home);
    stages
}

#[test]
fn agy_r6_control_baseline() {
    run_isolated("watchdog", 0);
    run_isolated("baseline", 1);
}
#[test]
fn agy_r6_t01_01_settings_lock() {
    for n in [2, 0, 1] {
        let stages = run_isolated("settings", n);
        for s in [
            "setup.enter",
            "status.enter",
            "setup.return",
            "status.return",
        ] {
            assert!(stages.iter().any(|x| x == s));
        }
    }
}
#[test]
fn agy_r6_t01_02_post_lock() {
    assert!(run_isolated("post", 1)
        .iter()
        .any(|s| s == "registration.boundary"));
}
#[test]
fn agy_r6_t01_03_launch_lock() {
    assert!(run_isolated("launch", 1)
        .iter()
        .any(|s| s == "launch.verified"));
}
#[test]
fn agy_r6_t02_01_intent() {
    run_isolated("intent", 1);
}
#[test]
fn agy_r6_t02_03_independent_link() {
    let stages = run_isolated("link", 0);
    let count = |name: &str| stages.iter().filter(|stage| *stage == name).count();
    assert_eq!(count("link.saved"), 1);
    assert_eq!(count("listener.restarted"), 2);
    assert_eq!(count("link.independent"), 3);
    assert_eq!(count("link.removed"), 1);
}
#[test]
fn agy_r6_t02_04_revoke_between() {
    run_isolated("revoke", 1);
}

#[test]
fn agy_r6_t02_slow_setup_discards_stale_snapshot() {
    let stages = run_isolated("slow_setup", 0);
    assert_eq!(stages.iter().filter(|s| *s == "stale.discarded").count(), 3);
}

#[test]
fn agy_r6_t02_watermark_before_launch_gate() {
    let stages = run_isolated("watermark", 1);
    for name in [
        "watermark.gate.free",
        "watermark.replaced",
        "watermark.rejected",
    ] {
        assert!(stages.iter().any(|s| s == name), "{stages:?}");
    }
}

#[test]
fn agy_r6_t03_02_lock_trace() {
    let stages = run_isolated("lock_trace", 1);
    for stage in [
        "trace.wait",
        "trace.timeout",
        "trace.released",
        "trace.route",
    ] {
        assert!(stages.iter().any(|s| s == stage));
    }
}

#[test]
fn agy_r6_t02_physical_setup_probe_is_bounded() {
    let stages = run_isolated("busy_setup", 0);
    for stage in [
        "probe.peak.1",
        "caller.timed.out",
        "write.done",
        "independent.read",
        "retries.bounded",
        "probe.recovered",
        "deadline.bounded",
        "deadline.recovered",
    ] {
        assert!(stages.iter().any(|s| s == stage), "{stages:?}");
    }
}

#[test]
fn agy_r6_t05_01_same_version() {
    run_isolated("peer1", 1);
}

#[test]
fn agy_r6_t05_02_mixed_version() {
    run_isolated("peer2", 1);
}

#[test]
fn agy_r6_t05_03_rejoin() {
    run_isolated("peer3", 1);
}

#[test]
fn agy_r6_t05_04_probe_matrix() {
    run_isolated("peer4", 1);
}

#[test]
fn agy_r6_t05_05_eligibility_drift() {
    run_isolated("peer5", 1);
}

#[test]
fn agy_r6_t05_06_help_switch() {
    run_isolated("peer6", 1);
}

#[test]
fn agy_r6_t05_07_round_trip() {
    run_isolated("peer7", 1);
}

#[test]
fn agy_r6_t05_08_one_probe() {
    run_isolated("peer8", 1);
}

#[test]
fn agy_r6_t05_09_announcement_owner() {
    run_isolated("peer9", 1);
}

#[test]
#[ignore = "仅临时根下的受控子进程"]
fn shadow_slow_probe() {
    use std::io::Write;
    assert_eq!(std::env::var("R6_CHILD").as_deref(), Ok("peer8"));
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(
        std::env::current_exe().unwrap(),
        home.join(".local/bin/agy")
    );
    std::thread::sleep(Duration::from_millis(400));
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(home.join("attempts"))
            .unwrap(),
        "probe"
    )
    .unwrap();
    eprintln!("authentication rejected");
    std::process::exit(1)
}

#[test]
fn agy_r6_t06_01_two_roots() {
    run_isolated("two_roots", 2);
}

#[test]
fn agy_r6_t06_02_partial_scan() {
    run_isolated("partial_scan", 2);
}

#[test]
fn agy_r6_t06_04_turn_order() {
    run_isolated("turn_order", 1);
}

#[test]
fn agy_r6_t06_05_actual_agentview() {
    run_isolated("agent_view", 1);
}
#[test]
fn agy_r6_t06_06_actual_server() {
    run_isolated("explicit_server", 1);
}
#[test]
fn agy_r6_t06_07_launch_override() {
    for name in ["override_config", "override_profile", "override_settings"] {
        run_isolated(name, 1);
    }
}

#[test]
fn agy_r6_t06_08_long_quiet_counterevidence() {
    run_isolated("long_quiet", 1);
}

#[test]
fn agy_r6_t06_09_other_old_frame() {
    run_isolated("foreign_owner", 2);
}
#[test]
fn agy_r6_t06_10_delivery_birth() {
    run_isolated("delivery_birth", 2);
}

#[test]
fn agy_r6_t07_01_nine_states() {
    run_isolated("nine_states", 1);
}

#[test]
fn agy_r6_t07_02_split_ops() {
    run_isolated("split_ops", 1);
}

#[test]
fn agy_r6_t07_04_direct_denial() {
    run_isolated("direct_denial", 1);
}

#[test]
fn agy_r6_t07_f1_hide_register() {
    run_isolated("f1_hide_register", 1);
}

#[test]
fn agy_r6_t07_f1_hide_launch() {
    run_isolated("f1_hide_launch", 1);
}

#[test]
fn agy_r6_t07_f1_hide_view() {
    run_isolated("f1_hide_view", 1);
}

#[test]
fn agy_r6_t07_f1_hide_registered() {
    let stages = run_checked("f1_hide_registered", 1, |home| {
        assert!(!home.join("delivery.started").exists());
        assert_eq!(
            resource_db(home)
                .query_row("SELECT COUNT(*) FROM agy_client_lease", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    });
    for marker in ["launch.final", "hidden.now", "registered.notSent"] {
        assert!(stages.iter().any(|s| s == marker), "{stages:?}");
    }
    assert!(!stages.iter().any(|s| s == "client.boundary"));
}

#[test]
fn agy_r6_t07_f1_auto() {
    run_isolated("f1_auto", 1);
}

#[test]
fn agy_r6_t07_f1_attach() {
    run_isolated("f1_attach", 1);
}

#[test]
fn agy_r6_t07_f1_server() {
    run_isolated("f1_server", 1);
}

#[test]
fn agy_r6_t07_f1_agent() {
    run_isolated("f1_agent", 1);
}

#[test]
fn agy_r6_t07_f1_server_agent() {
    run_isolated("f1_server_agent", 1);
}

#[test]
fn agy_r6_t07_f1_implicit_agent() {
    run_isolated("f1_implicit_agent", 1);
}

#[test]
fn agy_r6_t07_f1_independent() {
    run_isolated("f1_independent", 1);
}

#[test]
fn agy_r6_t07_f1_grant_aba() {
    run_isolated("f1_grant_aba", 1);
}

#[test]
fn agy_r6_t07_f1_grant_view() {
    run_isolated("f1_grant_view", 1);
}

#[test]
fn agy_r6_t07_f1_grant_register() {
    run_isolated("f1_grant_register", 1);
}

#[test]
fn agy_r6_t07_f1_grant_launch() {
    run_isolated("f1_grant_launch", 1);
}

#[test]
fn agy_r6_t07_f1_service_errors() {
    run_isolated("f1_service_errors", 1);
}

#[test]
fn agy_r6_t07_f1_busy_contract() {
    run_isolated("f1_busy_contract", 1);
}

#[test]
fn agy_r6_t07_f1_busy_turn() {
    run_isolated("f1_busy_turn", 1);
}

#[test]
fn agy_r6_t07_f1_hide_meta() {
    run_isolated("f1_hide_meta", 1);
}

#[test]
fn agy_r6_t07_f2_receipt_after_agent_view_default_change() {
    run_isolated("f2_drift", 1);
}
#[test]
fn agy_r6_t07_f2_app_receipt_is_get_only() {
    run_isolated("f2_app", 1);
}

#[test]
#[ignore = "受控 PTY 客户端"]
fn shadow_delivery() {
    use std::io::Write;
    let dir = std::env::current_dir().unwrap();
    assert!(dir
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("agy-r6-"));
    assert!(std::env::current_exe().unwrap() == dir.join(".local/bin/agy"));
    assert!(std::env::var_os("HOME").unwrap() == dir.as_os_str());
    let args = std::env::args().skip(7).collect::<Vec<_>>();
    assert!(
        args.len() == 4
            && args[0] == "--server"
            && args[1] == "--conversation"
            && args[2] == "window-a"
            && args[3] == "--prompt-interactive=r6-probe"
    );
    fs::write("delivery.owner", unsafe { libc::getppid() }.to_string()).unwrap();
    let mode = std::env::var("R6_CLIENT_CASE").unwrap_or_default();
    if mode == "lost" || mode == "eof" {
        // 只在本测试子进程丢弃 PTY，保持活体直到显式文件屏障放行。
        unsafe {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            if mode == "eof" {
                for fd in 0..3 {
                    libc::close(fd);
                }
            }
        }
    }
    let mut count = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open("delivery.started")
        .unwrap();
    writeln!(count, "1").unwrap();
    let interrupted = matches!(
        std::env::var("R6_CLIENT_CASE").as_deref(),
        Ok("launching" | "running")
    );
    let until = Instant::now()
        + Duration::from_secs(if mode == "late" {
            40
        } else if interrupted {
            18
        } else {
            6
        });
    while !dir.join("delivery.release").exists() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    if interrupted
        || matches!(
            mode.as_str(),
            "cut-change" | "eof" | "born" | "lost" | "late"
        )
    {
        return;
    }
    let path =
        dir.join(".gemini/antigravity-cli/brain/window-a/.system_generated/logs/transcript.jsonl");
    let index = fs::read_to_string("delivery.started")
        .unwrap()
        .lines()
        .count();
    let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(f,"{}",serde_json::json!({"conversation_id":"window-a","step_index":index,"type":"USER_INPUT","status":"DONE","source":"USER_EXPLICIT","created_at":chrono::Utc::now().to_rfc3339(),"content":"r6-probe"})).unwrap();
    drop(f);
    fs::write(dir.join("delivery.written"), b"1").unwrap();
    if dir.join("hold.exit").exists() {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !dir.join("allow.exit").exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
#[test]
fn agy_r6_t11_01_real_post() {
    let stages = run_isolated("t11_real", 1);
    assert!(stages.iter().any(|s| s == "trace.ok"));
}
#[test]
fn agy_r6_t11_02_double_click() {
    let stages = run_isolated("t11_double", 1);
    assert!(stages.iter().any(|s| s == "coalesce.leader"));
    assert!(stages.iter().any(|s| s == "coalesce.follower"));
}
#[test]
fn agy_r6_t11_03_handoff_fault() {
    for case in [
        "t11_before",
        "t11_read",
        "t11_spawn",
        "t11_busy",
        "t11_lost",
        "t11_retry",
        "t11_retry_spawn",
        "t11_retry_final",
        "t11_settle_resume",
        "t11_follow_fail",
        "t11_wait_revoke",
        "t11_wait_timeout",
    ] {
        let stages = run_isolated(case, 1);
        if case == "t11_spawn" {
            assert!(stages.iter().any(|s| s == "trace.fail"));
        }
        if case == "t11_read" {
            assert!(stages.iter().any(|s| s == "trace.first_packet.blocked"));
        }
        if case == "t11_before" {
            assert!(stages.iter().any(|s| s == "trace.registration.blocked"));
        }
        if case == "t11_settle_resume" {
            assert!(stages.iter().any(|s| s == "settle.resume.on.read"));
        }
        if case == "t11_follow_fail" {
            assert!(stages.iter().any(|s| s == "follower.not_promoted"));
        }
        if case == "t11_retry_final" {
            assert!(stages.iter().any(|s| s == "final.settlement.recovered"));
        }
        if case == "t11_wait_timeout" {
            assert!(stages.iter().any(|s| s == "follower.timeout.busy"));
            assert!(stages.iter().any(|s| s == "leader.released.after.timeout"));
        }
        if case == "t11_wait_revoke" {
            assert!(stages
                .iter()
                .any(|s| s == "waiter.revoked.leader.still.blocked"));
            assert!(stages.iter().any(|s| s == "waiter.revoked.no_write"));
        }
    }
}
#[test]
fn agy_r6_t11_04_before_effect() {
    for case in [
        "t11_root",
        "t11_revoke",
        "t11_turn",
        "t11_hidden",
        "t11_changed",
        "t11_generation",
        "t11_generation_handoff",
        "t11_launch_fail",
        "t11_limits",
    ] {
        let stages = run_isolated(case, 1);
        if case == "t11_turn" {
            assert!(stages.iter().any(|s| s == "trace.final.blocked"));
        }
        if case == "t11_generation" {
            assert!(stages.iter().any(|s| s == "generation.fresh.ready"));
            assert!(stages.iter().any(|s| s == "generation.old.ticket.rejected"));
        }
        if case == "t11_generation_handoff" {
            assert!(stages.iter().any(|s| s == "handoff.worker.paused"));
            assert!(stages.iter().any(|s| s == "handoff.worker.released"));
            assert!(stages.iter().any(|s| s == "generation.handoff.notSent"));
        }
        if case == "t11_launch_fail" {
            assert!(stages.iter().any(|s| s == "trace.launch.failed"));
            assert!(stages.iter().any(|s| s == "launch.fail.notSent"));
        }
    }
}
#[test]
fn agy_r6_t11_06_rejected_post() {
    run_isolated("t11_reject", 1);
    let stages = run_isolated("t11_devauth", 1);
    assert!(stages.iter().any(|s| s == "devauth.zero_write"));
    let stages = run_isolated("t11_lock", 1);
    assert!(stages.iter().any(|s| s == "view.lock_order.ok"));
}
#[test]
fn agy_r6_t11_07_stored_registration_trace() {
    let stages = run_isolated("t11_stored_fail", 1);
    assert!(stages.iter().any(|s| s == "stored.verification.failed"));
}
#[test]
fn agy_r6_t11_08_config_drift_zero_write() {
    let stages = run_isolated("t11_config_drift", 1);
    assert!(stages
        .iter()
        .any(|s| s == "config.drifted.during.verify_host"));
    assert!(stages.iter().any(|s| s == "config.drift.zero_write"));
    let stages = run_isolated("t11_config_drift_write", 1);
    assert!(stages
        .iter()
        .any(|s| s == "config.drifted.after.still_current"));
    assert!(stages.iter().any(|s| s == "config.drift.zero_write"));
}

#[test]
fn agy_r6_t12_06_two_gates_real_post() {
    let stages = run_isolated("t11_t12", 1);
    for expected in [
        "first.checking",
        "delivery.once",
        "t12.confirmed",
        "t12.second",
        "t12.trace",
    ] {
        assert!(stages.iter().any(|s| s == expected), "{expected}");
    }
}

#[test]
fn agy_r6_t12_01_match() {
    run_isolated("t11_match", 1);
}
#[test]
fn agy_r6_t12_01_match_competition() {
    run_isolated("t11_compete", 1);
}
#[test]
fn agy_r6_t12_02_confirm() {
    run_isolated("t11_confirm", 1);
}
#[test]
fn agy_r6_t12_04_race() {
    run_isolated("t11_race", 1);
}
#[test]
fn agy_r6_t12_06_two_gates() {
    run_isolated("t11_reverse", 1);
}
#[test]
fn agy_r6_t12_07_legacy_owner() {
    run_isolated("t11_legacy", 1);
}

fn resource_db(home: &std::path::Path) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        home.join(".tuvis/tuvis.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

#[test]
fn agy_r6_t13_01_client_exit() {
    for (case, expected) in [("t11_real", "natural"), ("t11_launch_fail", "notCreated")] {
        run_checked(case, 1, |home| {
            let c = resource_db(home);
            let verdict: Option<String> = c
                .query_row(
                    "SELECT verdict FROM agy_client_history WHERE action='a11'",
                    [],
                    |r| r.get(0),
                )
                .ok();
            assert_eq!(
                verdict.as_deref(),
                Some(expected),
                "必须持久记录本代原始退出或明确创建失败"
            );
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM agy_client_lease", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        });
    }
}

#[test]
fn agy_r6_t13_03_platform_reap() {
    run_checked("t11_real", 1, |home| {
        let c = resource_db(home);
        let sample: Option<(i64, i64)> = c
            .query_row(
                "SELECT elapsed_ms,peak_kib FROM agy_client_history WHERE action='a11'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        assert!(
            sample.is_some_and(|(elapsed, peak)| (0..30000).contains(&elapsed) && peak > 0),
            "缺少本代耗时或真实峰值"
        );
    });
}

#[test]
fn agy_r6_t13_04_parent_restart() {
    for mode in ["before", "launching", "running"] {
        run_mode("t11_real", 1, mode, |home| {
            let c = resource_db(home);
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM agy_client_lease", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                0
            );
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM agy_client_history", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
        });
    }
    run_checked("t11_real", 1, |home| {
        assert_ne!(
            fs::read_to_string(home.join("application.pid")).unwrap(),
            fs::read_to_string(home.join("delivery.owner")).unwrap(),
            "实际子进程必须由独立监督者持有"
        );
    });
}

#[test]
fn agy_r6_t13_02_lost_owner() {
    run_checked("t11_t12", 1, |home| {
        let c = resource_db(home);
        assert_eq!(
            c.query_row(
                "SELECT COUNT(DISTINCT generation) FROM agy_client_history WHERE verdict='natural'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .ok(),
            Some(2),
            "两代业务核销不得替代原句柄退出"
        );
    });
}

#[test]
#[ignore = "仅由同一影子应用的匿名通道调用"]
fn shadow_supervisor() {
    std::process::exit(multi_agents_manager_lib::shadow_owner())
}

#[test]
fn agy_r6_t13_01_client_exit_controlled() {
    run_mode("t11_real", 1, "stop", |home| {
        let c = resource_db(home);
        assert_eq!(
            c.query_row(
                "SELECT verdict FROM agy_client_history WHERE stopped=1",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "terminated"
        );
    });
}
#[test]
fn agy_r6_t13_04_parent_restart_authority() {
    for mode in ["root", "busy", "record", "grant", "listener"] {
        let stages = run_mode("t11_real", 1, mode, |_| {});
        assert!(stages.iter().any(|s| s == "client.drift"));
        assert!(stages.iter().any(|s| s == "drift.notSent"));
    }
}

#[test]
fn agy_r6_t13_02_lost_owner_kernel() {
    for mode in ["eof", "lost", "born"] {
        let stages = run_mode("t11_real", 1, mode, |home| {
            let c = resource_db(home);
            let (kind, born): (String, Option<i64>) = c
                .query_row("SELECT verdict,born FROM agy_client_history", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(
                kind,
                if mode == "lost" {
                    "exitObserved"
                } else {
                    "natural"
                }
            );
            assert_eq!(born.is_none(), mode == "born");
        });
        assert!(stages.iter().any(|s| s == "loss.protected"));
    }
}
#[test]
fn agy_r6_t13_03_platform_reap_deadline() {
    run_mode("t11_real", 1, "late", |home| {
        let c = resource_db(home);
        assert_eq!(
            c.query_row(
                "SELECT COUNT(*) FROM agy_client_history WHERE stopped=1 AND elapsed_ms>=30000",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            fs::read_to_string(home.join("stop.calls"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    });
}

#[test]
fn agy_r6_t13_01_client_exit_invalid_role() {
    let root = tempfile::Builder::new()
        .prefix("agy-r6-")
        .tempdir()
        .unwrap();
    let home = root.path().canonicalize().unwrap().join("home");
    fs::create_dir(&home).unwrap();
    let role = "--tuvis-agy-client-owner-v1";
    let parent = std::env::current_exe().unwrap();
    let app = if parent.file_name().unwrap() == "agy_r6_flow" {
        let path = parent.with_file_name("tuvis");
        assert_eq!(path.canonicalize().unwrap(), path);
        assert!(path.is_file() && parent.with_file_name("tuvis-hook-listener").is_file());
        path
    } else {
        std::path::PathBuf::from(env!("CARGO_BIN_EXE_tuvis"))
    };
    for args in [
        vec![role],
        vec![role, "extra"],
        vec!["extra", role],
        vec!["--tuvis-agy-client-owner-v1=bad"],
    ] {
        let out = Command::new(&app)
            .env("HOME", &home)
            .env("TUVIS_HOME", &home)
            .env("CFFIXED_USER_HOME", &home)
            .env("USERPROFILE", &home)
            .current_dir(&home)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(matches!(out.status.code(), Some(64 | 65)));
        assert!(out.stdout.is_empty() && !home.join(".tuvis").exists());
    }
}

#[test]
fn agy_r6_t13_fix1_pair_rotation() {
    run_mode("t11_real", 1, "repair", |_| {});
}
#[test]
fn agy_r6_t13_fix1_pair_hold() {
    run_mode("t11_real", 1, "hold", |_| {});
}
#[test]
fn agy_r6_t13_fix1_disconnect() {
    run_mode("t11_real", 1, "disconnect", |_| {});
}
#[test]
fn agy_r6_t13_fix1_competing() {
    run_mode("t11_real", 1, "same-root", |_| {});
}
#[test]
fn agy_r6_t13_fix1_decline() {
    run_mode("t11_real", 1, "decline", |_| {});
}
#[test]
fn agy_r6_t13_fix1_controls() {
    for mode in ["different", "other-root"] {
        let events = run_mode("t11_real", 1, mode, |_| {});
        assert!(events.iter().any(|e| e == "client.drift"));
    }
}

#[test]
fn agy_r6_t13_fix1_unread() {
    for mode in ["unread", "ready-unread"] {
        let stages = run_mode("t11_real", 1, mode, |_| {});
        assert!(stages.iter().any(|s| s == "handshake.expired"));
    }
}
#[test]
#[ignore = "显式延长影子宿主与原服务，用现有采样器覆盖退出后 150 秒"]
fn agy_r6_t13_sampling_150s() {
    let stages = run_mode("t11_real", 1, "sampling", |home| {
        let rows: serde_json::Value =
            serde_json::from_slice(&fs::read(home.join("antigravity-dev-metrics.json")).unwrap())
                .unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        let m = &rows[0];
        for k in [
            "clientExitMs",
            "inputVisibleMs",
            "clientPeakKib",
            "baselineKib",
            "afterExit5sKib",
            "afterExit30sKib",
            "afterExit90sKib",
            "afterExit150sKib",
            "originalWindowAlive",
            "serviceAlive",
        ] {
            assert!(m.get(k).is_some());
            eprintln!("T13 {k}={}", m[k]);
        }
        assert_eq!(m["serviceAlive"], true);
        assert_eq!(m["originalWindowAlive"], true);
    });
    assert_eq!(
        stages
            .iter()
            .filter(|s| s.as_str() == "sample.free")
            .count(),
        4
    );
}

fn gate_case(mode: &str, expected: &str) {
    let events = run_mode("t11_real", 1, mode, |_| {});
    for marker in ["gate.contended", "gate.changed", expected] {
        assert!(events.iter().any(|s| s == marker), "{events:?}");
    }
}
#[test]
fn agy_r6_t13_fix2_gate_disconnect() {
    gate_case("gate-disconnect", "drift.notSent")
}
#[test]
fn agy_r6_t13_fix2_gate_competing() {
    gate_case("gate-same", "drift.notSent")
}
#[test]
fn agy_r6_t13_fix2_gate_other() {
    gate_case("gate-other", "delivery.once")
}
#[test]
fn agy_r6_t13_fix2_ready_query() {
    let events = run_mode("t11_real", 1, "ready-query", |_| {});
    for marker in ["first.query.failed", "safe.reconciled"] {
        assert!(events.iter().any(|s| s == marker), "{events:?}");
    }
}
