#![cfg(all(target_os = "windows", feature = "opencode-coordinator-tests"))]
//! Windows OpenCode 原生 SSE 撤权/来源旋转窗口的隔离回归。
//!
//! 覆盖九条真实 Router 路径（`remote::server::router`）：
//! 1. 设备已过 gate、仍停在 `resolve_windows_read_context` 的异步握手时被撤权，
//!    被撤设备不得收到任何 `revision`，另一设备继续收修订；
//! 2. 设备已建立 SSE 流后被撤权，只有该设备断流，另一设备继续；
//! 3. SSE 补读（建连/断流重连共用同一触发点）被真实暂停在最后一次读（inbox）时，
//!    同一来源的登记凭据发生旋转：放行后旧补读不得发布修订，另一来源继续推进；
//! 4. 表单结果读被真实暂停在 detail 应答时，同一来源的登记凭据发生旋转：
//!    放行后旧结果必须以受控 404 失效（不泄露旧答案），另一来源继续可读；
//! 5. 设备已过 gate、仍停在上游 view 的 inbox 读时被撤权：被撤设备不得收到
//!    正文，也不得把暂停期间的旧快照发布为共享修订；另一设备仍可读；
//! 6. 表单结果 detail 读被暂停时被撤权：不得回显旧答案；另一设备仍可读；
//! 7. view 上游读结束后的最终登记复核（`commit_windows` -> `discover`）被暂停时
//!    被撤权：不得把暂停期间的旧快照发布为共享修订；另一设备仍可读；
//! 8. 最终登记复核开始后，提交侧被 DeviceStore 连接锁挡住、期间轮换同一来源的
//!    登记凭据：连接锁仍被占用时请求必须以 503 `OC_READ_BUSY` 受控拒绝，
//!    不得在锁上排队后发布旧快照；另一来源仍可读。
//! 9. 表单结果 detail 读已返回、交付设备复核前，DeviceStore 连接锁被占住：
//!    请求必须以 503 `OC_READ_BUSY` 在锁释放前受控收尾，不得排队后返回旧答案；
//!    锁释放后另一有效设备与来源仍可读。
//!
//! 共同纪律：暂停发生在真实回环 HTTP 应答上（不是内存桩）；旋转只改登记文件，
//! 服务端仍接受旧凭据，因此若缺少发布/返回侧复核，旧结果会被错误地当成当前结果。
//! 夹具只记录方法/路径，从不记录 `Authorization`；断言响应与记录中都没有凭据。
//!
//! 零真实副作用：temp home + 内存设备库 + 本进程回环假服务 + rustc 编译的最小
//! `opencode.exe` 子进程；不启动产品、不做真实配对、不读生活数据。
//!
//! 握手控制的确定性来源：无 `windowIdentity` 的 Windows events 路径会经
//! `resolve_native_context_with` -> `find_session_sync` -> `fresh_session_source`
//! 进入 `spawn_blocking`。夹具在该注入缝上放一个一次性 hold：请求进入后通知测试，
//! 测试完成撤权再放行。因此撤权恰好发生在 SSE 注册之前，不依赖 sleep 竞速。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::body::BodyDataStream;
use axum::extract::Path as AxumPath;
use axum::http::{header, Method, StatusCode};
use axum::response::IntoResponse as _;
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine as _;
use futures::StreamExt as _;
use http_body_util::BodyExt as _;
use multi_agents_manager_lib::inject::engine::RealInjector;
use multi_agents_manager_lib::monitor::opencode_observation::{
    collect_once_in_for_tests, production_process_fact,
};
use multi_agents_manager_lib::remote::pairing::{
    persist_device, revoke_device, DeviceStore, NewDevice,
};
use multi_agents_manager_lib::remote::server::{router, CreateTaskHub, RemoteState, SseRegistry};
use multi_agents_manager_lib::services::opencode_native::{DiscoveryInput, NativeHub};
use multi_agents_manager_lib::session::{
    AgentType, ProcessForm, Session, SessionStatus, SessionsResponse,
};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tower::ServiceExt as _;

#[path = "support/opencode_http.rs"]
mod opencode_http;
#[path = "support/opencode_windows_live.rs"]
mod opencode_windows_live;

use opencode_windows_live::{
    fixture_executable, ServicePeer, ServiceTarget, WindowProcess, FAKE_EXPLICIT_PASSWORD,
    FAKE_REGISTERED_PASSWORD, SERVICE_VERSION,
};

type LiveProcessFact = Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>;

const DEVICE_A: &str = "dev-win-revoke-a";
const DEVICE_B: &str = "dev-win-revoke-b";
const COOKIE_A: &str = "mam_device=dev-win-revoke-a";
const COOKIE_B: &str = "mam_device=dev-win-revoke-b";
const SERVICE_A_ID: &str = "svc-win-revoke-a";

/// 一次性握手 hold：closure 在 `fresh_session_source` 内进入后阻塞，直到测试撤权完成。
struct HandshakeHold {
    state: StdMutex<HoldState>,
    released: Condvar,
}

#[derive(Default)]
struct HoldState {
    armed: bool,
    entered: bool,
    released: bool,
    /// 夹具 backstop 是否先于显式放行到期。超时只能解开阻塞以免挂住 runtime，
    /// 但用例随后必须据此失败，绝不能把“产品已提前跑完”当成正常结果。
    timed_out: bool,
    skip_entries: usize,
}

impl HandshakeHold {
    fn new() -> Self {
        Self {
            state: StdMutex::new(HoldState::default()),
            released: Condvar::new(),
        }
    }

    fn arm(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.armed = true;
        state.entered = false;
        state.released = false;
    }

    /// 在 `spawn_blocking` 的同步闭包里调用；阻塞不会卡 tokio worker。
    fn enter(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.armed {
            return;
        }
        state.armed = false;
        state.entered = true;

        // 测试失败也必须让阻塞线程最终返回，避免 runtime 关闭时挂住。
        let deadline = Instant::now() + HOLD_BACKSTOP;
        while !state.released {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (guard, _) = self
                .released
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }
    }

    async fn wait_entered(&self, deadline: Instant) {
        loop {
            if self.state.lock().unwrap_or_else(|e| e.into_inner()).entered {
                return;
            }
            if Instant::now() >= deadline {
                panic!("events 请求未在 10s 内进入异步握手（fresh_session_source 未被调用）");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.released = true;
        self.released.notify_all();
    }
}

/// panic 展开时也放行握手线程，避免失败用例拖住 blocking 线程池。
struct HoldRelease<'a>(&'a HandshakeHold);

impl Drop for HoldRelease<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// 一次性进程事实闸：命中后通知测试，并阻塞在同步 `process_fact` 回调里直到放行。
///
/// `process_fact` 由 `discover` 在 tokio worker 上同步调用（不是 `spawn_blocking`），
/// 因此用 `Condvar` 阻塞；消费本闸的用例必须使用多线程 runtime，保证测试任务
/// 仍能推进撤权。backstop 只避免失败用例把 worker 永久挂住；到期会打标并让用例失败。
struct ProcessFactHold {
    state: StdMutex<HoldState>,
    released: Condvar,
    entered_notify: Notify,
}

impl ProcessFactHold {
    fn new() -> Self {
        Self {
            state: StdMutex::new(HoldState::default()),
            released: Condvar::new(),
            entered_notify: Notify::new(),
        }
    }

    fn arm(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.armed = true;
        state.entered = false;
        state.released = false;
        state.timed_out = false;
        // 准入取证的 descriptor 终验先调用一次；下一次才是 commit 的终验。
        state.skip_entries = 1;
    }

    /// 在同步 `process_fact` 回调内调用；未武装时立即返回。
    fn enter(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.armed {
            return;
        }
        if state.skip_entries > 0 {
            state.skip_entries -= 1;
            return;
        }
        state.armed = false;
        state.entered = true;
        drop(state);
        // 显式事件：测试不再靠轮询 entered 标志来抢时序。
        self.entered_notify.notify_waiters();

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + HOLD_BACKSTOP;
        while !state.released {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // 只解开阻塞防止 runtime 永久挂住；打标后用例必须失败。
                state.timed_out = true;
                self.entered_notify.notify_waiters();
                break;
            }
            let (guard, _) = self
                .released
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }
    }

    async fn wait_entered(&self, label: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            // 先建 notified future 再查状态，避免 enter 恰好发生在“查完状态、开始等”之间。
            let notified = self.entered_notify.notified();
            {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.timed_out {
                    panic!(
                        "{label}：process_fact 闸门 backstop（{}s）先到期并已提前放行请求，测试失效",
                        HOLD_BACKSTOP.as_secs()
                    );
                }
                if state.entered {
                    return;
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!(
                    "{label}：最终登记复核未在 {}s 内进入 process_fact 注入缝",
                    WAIT.as_secs()
                );
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(remaining) => {}
            }
        }
    }

    /// 释放/断言前调用：若 backstop 抢跑，用例必须以明确归因失败。
    fn assert_not_timed_out(&self, label: &str) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            !state.timed_out,
            "{label}：process_fact 闸门 backstop（{}s）先到期并已提前放行请求；禁止把产品成功当结果",
            HOLD_BACKSTOP.as_secs()
        );
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.released = true;
        self.released.notify_all();
    }
}

/// panic 展开时也放行 process_fact 回调，避免阻塞的 worker 拖住 runtime。
struct ProcessFactRelease<'a>(&'a ProcessFactHold);

impl Drop for ProcessFactRelease<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// 确定性占住生产 `DeviceStore` 连接锁（提交发布与设备吊销共用的一把锁）。
///
/// 独立线程先进入 `with` 并通知测试，再阻塞到显式放行；因此“提交此刻取不到
/// 设备库锁”不依赖 sleep 竞速。backstop 只防挂住；真正到期时必须让用例失败。
struct DeviceStoreHold {
    released: Arc<(StdMutex<bool>, Condvar)>,
    timed_out: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DeviceStoreHold {
    fn acquire(store: DeviceStore, label: &str) -> Self {
        let released = Arc::new((StdMutex::new(false), Condvar::new()));
        let released_in_thread = Arc::clone(&released);
        let timed_out = Arc::new(AtomicBool::new(false));
        let timed_out_in_thread = Arc::clone(&timed_out);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            store.with(|_| {
                locked_tx
                    .send(())
                    .expect("DeviceStore hold：通知测试连接锁已占用");
                let (flag, condvar) = &*released_in_thread;
                let mut released = flag.lock().unwrap_or_else(|e| e.into_inner());
                let deadline = Instant::now() + HOLD_BACKSTOP;
                while !*released {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        timed_out_in_thread.store(true, Ordering::SeqCst);
                        break;
                    }
                    let (guard, _) = condvar
                        .wait_timeout(released, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    released = guard;
                }
            });
        });
        if locked_rx.recv_timeout(WAIT).is_err() {
            // 拿不到锁也要让持锁线程退出，避免失败用例留下阻塞线程。
            let (flag, condvar) = &*released;
            *flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
            condvar.notify_all();
            let _ = thread.join();
            panic!(
                "{label}：未能在 {}s 内占住 DeviceStore 连接锁",
                WAIT.as_secs()
            );
        }
        Self {
            released,
            timed_out,
            thread: Some(thread),
        }
    }

    /// 释放后调用：backstop 若抢跑，用例必须以明确归因失败。
    fn assert_not_timed_out(&self, label: &str) {
        assert!(
            !self.timed_out.load(Ordering::SeqCst),
            "{label}：DeviceStore 持锁 backstop（{}s）先到期并提前放行；禁止把产品成功当结果",
            HOLD_BACKSTOP.as_secs()
        );
    }

    fn release(&mut self) {
        let (flag, condvar) = &*self.released;
        *flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
        condvar.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for DeviceStoreHold {
    fn drop(&mut self) {
        self.release();
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    state: Arc<RemoteState>,
    app: axum::Router,
    handshake_hold: Arc<HandshakeHold>,
}

impl Fixture {
    fn live(
        temp: tempfile::TempDir,
        discovery: DiscoveryInput,
        process_fact: LiveProcessFact,
        build: impl FnOnce(&Path) -> Vec<Session>,
    ) -> Self {
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建夹具项目目录");
        let project = project.canonicalize().expect("夹具项目目录 realpath");
        let sessions = build(&project);
        let total_count = sessions.len();
        let response = SessionsResponse {
            sessions,
            total_count,
            waiting_count: 0,
        };
        let ordinary_response = response.clone();
        let fresh_response = response;

        let handshake_hold = Arc::new(HandshakeHold::new());
        let fresh_hold = Arc::clone(&handshake_hold);

        // 设备门走进程内库；不会读写真实 ~/.tuvis。
        let store = DeviceStore::memory();
        persist_fixture_device(&store, DEVICE_A, "Windows 撤权夹具 A");
        persist_fixture_device(&store, DEVICE_B, "Windows 撤权夹具 B");

        let hub = NativeHub::with_sources(store.clone(), discovery, process_fact, None, None);

        let state = Arc::new(RemoteState {
            confirm_source: Box::new(|_, _, _| Err("测试未配置严格确认源".into())),

            dsh_control: multi_agents_manager_lib::services::dsh_control::disabled_arc(),
            dsh_auto_adapt_source: Arc::new(|| true),
            dsh_console_mount: None,
            dsh_console_upstream_source: None,
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            capability_table: multi_agents_manager_lib::inject::capability::new_table(),
            session_source: Box::new(move || ordinary_response.clone()),
            board_snapshot_source: None,
            fresh_session_snapshot: {
                let source = move || {
                    fresh_hold.enter();
                    fresh_response.clone()
                };
                Box::new(
                    move |_| multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot {
                        data: source(),
                        window_creations: Default::default(),
                        version: 1,
                        epoch: 1,
                        degraded: false,
                        scanned_at: std::time::Instant::now(),
                        relay_observations: Vec::new(),
                    },
                )
            },
            pairing_counter: Box::new(Vec::new),
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: Arc::new(|_| 0usize),
            board_hidden_unhide: Arc::new(|_| 0usize),
            unread_mark_read: Arc::new(|_, _, _| ()),
            session_close: Arc::new(|_| Ok(())),
            store,
            host_source: Box::new(
                || serde_json::json!({ "host": { "name": "windows-revoke-fixture" } }),
            ),
            message_source: Box::new(|_, _, _| Err("fixture: 未注入会话内容源".to_string())),
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            sse_registry: Arc::new(SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: StdMutex::new(multi_agents_manager_lib::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: StdMutex::new(
                multi_agents_manager_lib::remote::pin::PinRateLimiter::global(),
            ),
            pin_source: Box::new(|| Some("1234".to_string())),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            injector: Arc::new(RealInjector),
            resume_spawner: Arc::new(|_: &multi_agents_manager_lib::inject::resume::SpawnSpec| {
                Ok(())
            }),
            create_hub: Arc::new(CreateTaskHub::stub()),
            archive_source: Box::new(Vec::new),
            archive_delete: Arc::new(|_| 0usize),
            confirm_probe: Arc::new(|_, _, _| true),
            dialog_probe: Arc::new(|_, _| None),
            screen_probe: Arc::new(|_, _| None),
            codex_control:
                multi_agents_manager_lib::remote::codex_ipc::CodexControlHub::disabled_arc(),
            desktop_language: Default::default(),
            opencode_native: Arc::new(hub),
        });
        let app = router(state.clone());
        Self {
            _temp: temp,
            state,
            app,
            handshake_hold,
        }
    }
}

fn persist_fixture_device(store: &DeviceStore, id: &str, name: &str) {
    let now = chrono::Utc::now().timestamp_millis();
    store
        .with(|conn| {
            persist_device(
                conn,
                &NewDevice {
                    id: id.to_string(),
                    name: name.to_string(),
                    ua: "ua-opencode-windows-revoke-fixture".to_string(),
                    origin_ip: format!("127.0.0.1#{id}"),
                    via: "lan".to_string(),
                    paired_at: now,
                },
            )
        })
        .expect("写入内存配对设备");
}

fn session_with_pid(id: &str, dir: &Path, pid: u32) -> Session {
    Session {
        turn_termination: multi_agents_manager_lib::session::TurnTermination::Unknown,

        dsh_instance_id: None,
        dsh_subagent: None,
        pending_object_id: None,
        status_uncertain: None,
        status_reason: None,
        id: id.to_string(),
        agent_type: AgentType::OpenCode,
        project_name: "windows-revoke-fixture-project".to_string(),
        // Windows 原生读要求 `/api/session/{id}` 的 location.directory 与本字段逐字一致。
        project_path: dir.to_string_lossy().into_owned(),
        title: None,
        git_branch: None,
        github_url: None,
        status: SessionStatus::Idle,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: "2026-11-26T00:00:00Z".to_string(),
        pid,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: ProcessForm::Cli,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
    }
}

fn register_service_a(home: &Path, service: &ServicePeer) -> PathBuf {
    let state_file = home.join(".local/state/opencode/service.json");
    std::fs::create_dir_all(state_file.parent().expect("登记文件父目录")).expect("创建登记目录");
    std::fs::write(
        &state_file,
        serde_json::json!({
            "id": SERVICE_A_ID,
            "version": SERVICE_VERSION,
            "url": service.endpoint(),
            "pid": std::process::id(),
            "password": FAKE_REGISTERED_PASSWORD,
        })
        .to_string(),
    )
    .expect("写 A 服务登记文件");
    state_file
}

struct Scenario {
    f: Fixture,
    home: PathBuf,
    sid_a: String,
    sid_b: String,
    service_a: ServicePeer,
    _service_b: ServicePeer,
    _window_a: WindowProcess,
    _window_b: WindowProcess,
}

/// 视图发布后持续刷新窗口观察（15s 新鲜窗），与生产 2s 采集同形。
struct CollectorGuard(tokio::task::JoinHandle<()>);

impl Drop for CollectorGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn start_collector(home: &Path) -> CollectorGuard {
    let home = home.to_path_buf();
    CollectorGuard(tokio::spawn(async move {
        loop {
            collect_once_in_for_tests(&home).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }))
}

impl Scenario {
    async fn start(sid_a: &str, sid_b: &str, boot_a: &str, boot_b: &str) -> Self {
        let temp = tempfile::tempdir().expect("创建撤权用例 tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("创建撤权用例 home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建撤权用例项目目录");
        let project = project.canonicalize().expect("撤权用例项目目录 realpath");
        let directory = project.to_string_lossy().into_owned();

        let service_a = ServicePeer::start("a", &directory, "来自撤权 A 服务的正文").await;
        let service_b = ServicePeer::start("b", &directory, "来自撤权 B 服务的正文").await;
        let state_file = register_service_a(&home, &service_a);

        let exe = fixture_executable();
        let window_a = WindowProcess::spawn(
            exe,
            &home,
            boot_a,
            sid_a,
            &directory,
            ServiceTarget::Ordinary {
                endpoint: service_a.endpoint().to_string(),
            },
        )
        .await;
        let window_b = WindowProcess::spawn(
            exe,
            &home,
            boot_b,
            sid_b,
            &directory,
            ServiceTarget::Explicit {
                endpoint: service_b.endpoint().to_string(),
                session_id: sid_b.to_string(),
            },
        )
        .await;
        window_a.wait_registration(&home).await;
        window_b.wait_registration(&home).await;

        let pid_a = window_a.pid();
        let pid_b = window_b.pid();
        let process_fact: LiveProcessFact = Arc::new(|pid: u32| production_process_fact(pid));
        let sid_a_owned = sid_a.to_string();
        let sid_b_owned = sid_b.to_string();
        let build_sid_a = sid_a_owned.clone();
        let build_sid_b = sid_b_owned.clone();
        let f = Fixture::live(
            temp,
            DiscoveryInput {
                state_file,
                home: home.clone(),
            },
            process_fact,
            move |project| {
                vec![
                    session_with_pid(&build_sid_a, project, pid_a),
                    session_with_pid(&build_sid_b, project, pid_b),
                ]
            },
        );

        // 采集器不在视图就绪前启动：view_until_ready 每拍自行采集，
        // 避免两个采集循环并发改写同一份全局观察态。
        Self {
            f,
            home,
            sid_a: sid_a_owned,
            sid_b: sid_b_owned,
            service_a,
            _service_b: service_b,
            _window_a: window_a,
            _window_b: window_b,
        }
    }
}

// ============================================================
// 来源旋转：真实回环应答可暂停的独立夹具
// ============================================================

const PAUSABLE_OPENAPI: &str = include_str!("fixtures/opencode-native/openapi.contract.json");
/// 并行全量跑时，测试任务本身可能被调度延迟到 10s 量级；外层等待放宽到 30s，
/// 给“进入闸门后、测试线程推进前”的调度抖动留余量。
const WAIT: Duration = Duration::from_secs(30);
/// 闸门/持锁夹具的最后兜底（只为失败用例不永久挂住 runtime）。**不得**短期超时：
/// 一旦兜底先于用例断言到期，ProcessFactHold/PausableHold 会静默放行，请求可能在
/// 测试观察前完成，造成 200 旧正文的假红/假绿。正常路径由 Drop/显式 release 收尾。
const HOLD_BACKSTOP: Duration = Duration::from_secs(120);
/// 旋转后的 A 凭据：只写进登记文件；服务 listener 仍只接受旧凭据。
/// 这样“过期”只能由发布/返回侧的来源复核发现，不能被 401 掩盖。
const ROTATED_SERVICE_A_PASSWORD: &str = "service-a-password-rotated";
/// 官方表单 detail 的答案文本：失效回执不得回显它。
const FORM_ANSWER_TEXT: &str = "blue";
/// view 暂停期间由上游读到的正文标记：撤权回执和共享视图都不得出现。
const VIEW_REVOKE_BODY: &str = "撤权窗口内读到的 A 正文";
/// 最终登记复核后、DeviceStore 持锁窗口内轮换登记时，暂停快照里的正文标记。
const LOCK_WAIT_ROTATE_BODY: &str = "DeviceStore 锁等待窗口内读到的 A 正文";
/// `process_fact` 放行到同步 `try_with` 之间只有内存比较（无 I/O）；该有界窗口
/// 只吸收线程调度延迟。锁在整个窗口内始终由测试线程占住：正确实现必须在此期间
/// 以显式 busy 结束；若实现在连接锁上排队，请求不会完成，窗口到期即 RED。
const DEVICE_STORE_BUSY_WAIT: Duration = Duration::from_secs(10);
/// DeviceStore 竞争受控拒绝的 HTTP/错误码契约（distinct busy，不是通用 409/403）。
const DEVICE_STORE_BUSY_STATUS: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const DEVICE_STORE_BUSY_CODE: &str = "OC_READ_BUSY";
/// 已建 SSE 在 DeviceStore 竞争下必须短暂收尾的上限：覆盖一次 1s 上游重连 +
/// 本机回环补读/发布；**不得**等到锁释放才完成（那会把 SSE 交付阻塞在锁上）。
const SSE_BUSY_CLOSE_WAIT: Duration = Duration::from_secs(10);
/// Task4 SSE 分片：竞争窗口内新增的正文标记；旧流不得把它对应的 revision 交给
/// 已建流，锁释放后的重连必须看到它。
const SSE_BUSY_BODY: &str = "DeviceStore 竞争窗口内新增的 A 正文";

/// 一次性应答闸：命中后通知测试，阻塞到测试放行（backstop 仅避免失败用例挂住 runtime）。
struct PausableHold {
    armed: AtomicBool,
    started: Notify,
    release: Notify,
}

impl PausableHold {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            armed: AtomicBool::new(true),
            started: Notify::new(),
            release: Notify::new(),
        })
    }

    async fn pass(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.started.notify_one();
            let _ = tokio::time::timeout(HOLD_BACKSTOP, self.release.notified()).await;
        }
    }

    fn release(&self) {
        self.release.notify_one();
    }
}

/// 用例失败时也放行被暂停的上游应答，避免 backstop 拖住测试二进制。
struct PausableRelease(Arc<PausableHold>);

impl Drop for PausableRelease {
    fn drop(&mut self) {
        self.0.release();
    }
}

struct PausableService {
    endpoint: String,
    pid: u32,
    version: String,
    /// 当前登记凭据的认证串；只用于比较，**不记录、不回显**。
    auth: String,
    /// 旋转后的登记凭据（可选）：只用于给「旋转后的新客户端」一个可识别的
    /// 401，借此把“它已经越过读锁”变成确定性的测试信号。
    rotated_auth: StdMutex<Option<String>>,
    /// 一旦观察到旋转凭据的请求就通知测试。
    rotated_auth_seen: Notify,
    directory: String,
    messages: StdMutex<Vec<Value>>,
    forms: StdMutex<Vec<Value>>,
    permissions: StdMutex<Vec<Value>>,
    event_connects: AtomicUsize,
    requests: AtomicUsize,
    writes: AtomicUsize,
    paths: StdMutex<Vec<String>>,
    inbox_hold: StdMutex<Option<Arc<PausableHold>>>,
    form_detail_hold: StdMutex<Option<Arc<PausableHold>>>,
}

fn basic_auth(password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
    )
}

/// 与 support 的 `ServicePeer` 同构，但允许把指定 REST 应答真实暂停到测试放行。
struct PausablePeer {
    endpoint: String,
    state: Arc<PausableService>,
    task: tokio::task::JoinHandle<()>,
}

impl PausablePeer {
    async fn start(tag: &str, directory: &str, message: &str, password: &str) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind 可暂停回环服务 listener");
        let port = listener.local_addr().expect("可暂停服务地址").port();
        let endpoint = format!("http://127.0.0.1:{port}");
        let state = Arc::new(PausableService {
            endpoint: endpoint.clone(),
            pid: std::process::id(),
            version: SERVICE_VERSION.to_string(),
            auth: basic_auth(password),
            rotated_auth: StdMutex::new(None),
            rotated_auth_seen: Notify::new(),
            directory: directory.to_string(),
            messages: StdMutex::new(vec![json!({
                "type": "user",
                "id": format!("msg-{tag}-1"),
                "text": message,
                "time": { "created": 1 },
            })]),
            forms: StdMutex::new(Vec::new()),
            permissions: StdMutex::new(Vec::new()),
            event_connects: AtomicUsize::new(0),
            requests: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            paths: StdMutex::new(Vec::new()),
            inbox_hold: StdMutex::new(None),
            form_detail_hold: StdMutex::new(None),
        });
        let app = pausable_router(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            endpoint,
            state,
            task,
        }
    }

    fn endpoint(&self) -> &str {
        &self.endpoint
    }

    fn event_connects(&self) -> usize {
        self.state.event_connects.load(Ordering::SeqCst)
    }

    fn requests(&self) -> usize {
        self.state.requests.load(Ordering::SeqCst)
    }

    fn writes(&self) -> usize {
        self.state.writes.load(Ordering::SeqCst)
    }

    fn paths(&self) -> Vec<String> {
        self.state.paths.lock().unwrap().clone()
    }

    fn path_count(&self, target: &str) -> usize {
        self.state
            .paths
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.as_str() == target)
            .count()
    }

    fn append_user_message(&self, id: &str, text: &str) {
        let mut messages = self.state.messages.lock().unwrap();
        let created = messages.len() as i64 + 1;
        messages.push(json!({
            "type": "user",
            "id": id,
            "text": text,
            "time": { "created": created },
        }));
    }

    /// 测试专用：删除一条消息，让「已读未发布」的旧快照与恢复后的来源产生
    /// 可观测差异；生产读取不会在单次刷新中途回滚消息。
    fn remove_user_message(&self, id: &str) {
        self.state
            .messages
            .lock()
            .unwrap()
            .retain(|message| message["id"].as_str() != Some(id));
    }

    fn arm_inbox_hold(&self) -> Arc<PausableHold> {
        let hold = PausableHold::new();
        *self.state.inbox_hold.lock().unwrap() = Some(Arc::clone(&hold));
        hold
    }

    fn arm_form_detail_hold(&self) -> Arc<PausableHold> {
        let hold = PausableHold::new();
        *self.state.form_detail_hold.lock().unwrap() = Some(Arc::clone(&hold));
        hold
    }

    /// 让旋转后的新客户端可被识别：它一旦发请求就 401 并通知测试。
    fn arm_rotated_password(&self, password: &str) {
        *self.state.rotated_auth.lock().unwrap() = Some(basic_auth(password));
    }

    fn disarm_rotated_password(&self) {
        *self.state.rotated_auth.lock().unwrap() = None;
    }

    /// 旋转凭据请求的确定性信号（见 [`arm_rotated_password`]）。
    async fn wait_rotated_auth_seen(&self, label: &str) {
        tokio::time::timeout(
            Duration::from_secs(20),
            self.state.rotated_auth_seen.notified(),
        )
        .await
        .unwrap_or_else(|_| panic!("{label}：未在 20s 内等到旋转凭据的发现请求"));
    }
}

impl Drop for PausablePeer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn pausable_router(state: Arc<PausableService>) -> Router {
    let info_state = Arc::clone(&state);
    let session_state = Arc::clone(&state);
    let message_state = Arc::clone(&state);
    let form_state = Arc::clone(&state);
    let form_detail_state = Arc::clone(&state);
    let permission_state = Arc::clone(&state);
    let inbox_state = Arc::clone(&state);
    let global_form_state = Arc::clone(&state);
    let global_permission_state = Arc::clone(&state);
    let events_state = Arc::clone(&state);
    let meter = Arc::clone(&state);

    Router::new()
        .route(
            "/openapi.json",
            get(|| async move {
                let contract: Value = serde_json::from_str(PAUSABLE_OPENAPI)
                    .expect("OpenAPI 契约夹具必须是合法 JSON");
                Json(contract)
            }),
        )
        .route(
            "/api/info",
            get(move || {
                let state = Arc::clone(&info_state);
                async move {
                    Json(json!({
                        "version": state.version.clone(),
                        "pid": state.pid,
                        "urls": [state.endpoint.clone()],
                    }))
                }
            }),
        )
        .route(
            "/api/session/{session_id}",
            get(move |AxumPath(session_id): AxumPath<String>| {
                let state = Arc::clone(&session_state);
                async move {
                    // Windows 原生读要求 location.directory 与卡片 project_path 逐字一致。
                    Json(json!({
                        "data": {
                            "id": session_id,
                            "location": { "directory": state.directory.clone() },
                        }
                    }))
                }
            }),
        )
        .route(
            "/api/session/{session_id}/message",
            get(move || {
                let state = Arc::clone(&message_state);
                async move {
                    // 文档尾页：cursor:null 表示无下一页（投影 complete=true）。
                    Json(json!({
                        "data": state.messages.lock().unwrap().clone(),
                        "cursor": null,
                    }))
                }
            }),
        )
        .route(
            "/api/session/{session_id}/form",
            get(move || {
                let state = Arc::clone(&form_state);
                async move { Json(json!({ "data": state.forms.lock().unwrap().clone() })) }
            }),
        )
        .route(
            "/api/session/{session_id}/form/{form_id}",
            get(
                move |AxumPath((session_id, form_id)): AxumPath<(String, String)>| {
                    let state = Arc::clone(&form_detail_state);
                    async move {
                        let hold = state.form_detail_hold.lock().unwrap().clone();
                        if let Some(hold) = hold {
                            hold.pass().await;
                        }
                        Json(json!({
                            "data": {
                                "id": form_id,
                                "sessionID": session_id,
                                "title": "Questions",
                                "fields": [{
                                    "key": "q0",
                                    "title": "Color",
                                    "type": "string",
                                    "required": true,
                                    "options": [{
                                        "value": FORM_ANSWER_TEXT,
                                        "label": FORM_ANSWER_TEXT,
                                    }],
                                    "custom": true,
                                }],
                                "state": {
                                    "status": "answered",
                                    "answer": { "q0": FORM_ANSWER_TEXT },
                                },
                            }
                        }))
                    }
                },
            ),
        )
        .route(
            "/api/session/{session_id}/permission",
            get(move || {
                let state = Arc::clone(&permission_state);
                async move { Json(json!({ "data": state.permissions.lock().unwrap().clone() })) }
            }),
        )
        .route(
            "/api/session/{session_id}/inbox",
            get(move |AxumPath(_session_id): AxumPath<String>| {
                let state = Arc::clone(&inbox_state);
                async move {
                    let hold = state.inbox_hold.lock().unwrap().clone();
                    if let Some(hold) = hold {
                        hold.pass().await;
                    }
                    Json(json!({ "data": [] }))
                }
            }),
        )
        // 全局回退端点（会话级列表不可用时才会被读；这里给确定空页）。
        .route(
            "/api/form",
            get(move || {
                let state = Arc::clone(&global_form_state);
                async move { Json(json!({ "data": state.forms.lock().unwrap().clone() })) }
            }),
        )
        .route(
            "/api/permission/request",
            get(move || {
                let state = Arc::clone(&global_permission_state);
                async move {
                    Json(json!({
                        "location": { "directory": state.directory.clone() },
                        "data": state.permissions.lock().unwrap().clone(),
                    }))
                }
            }),
        )
        .route(
            "/api/event",
            get(move || {
                let state = Arc::clone(&events_state);
                async move { pausable_events(state).await }
            }),
        )
        .fallback(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "fixture route not found" })),
            )
        })
        // 计数层先于路由执行：请求日志只含方法/路径，凭据头仅用于比较。
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let state = Arc::clone(&meter);
                async move {
                    state.requests.fetch_add(1, Ordering::SeqCst);
                    if request.method() != Method::GET {
                        state.writes.fetch_add(1, Ordering::SeqCst);
                    }
                    state.paths.lock().unwrap().push(format!(
                        "{} {}",
                        request.method(),
                        request.uri().path()
                    ));
                    let authorization = request
                        .headers()
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok());
                    let rotated = state.rotated_auth.lock().unwrap().clone();
                    if authorization != Some(state.auth.as_str()) {
                        if rotated
                            .as_deref()
                            .is_some_and(|rotated| authorization == Some(rotated))
                        {
                            state.rotated_auth_seen.notify_one();
                        }
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    next.run(request).await
                }
            },
        ))
}

/// 最小 `/api/event`：建连后保持打开，直到测试/peer 结束。
///
/// 本夹具**不提供** live 断流：support `ServicePeer` 的 watch 计数与订阅之间
/// 没有“已订阅”就绪信号，测试若在两步之间推进代数会丢掉本次断开（review
/// 现场：B 在 20s 内只有 1 条 `/api/event`）。本文件的 SSE 用例只把这条流当作
/// “保持打开”的订阅者；需要上游断流重连的 Task4 场景继续用 support 夹具，
/// 这里不重复。
///
/// 生产 `read_events` 在 Windows 已核验连接上每次（重）连成功都会发一次补读
/// 信号，帧内容本身不参与判断，正文一律由会话 REST 端点补读。
async fn pausable_events(state: Arc<PausableService>) -> axum::response::Response {
    state.event_connects.fetch_add(1, Ordering::SeqCst);
    let stream =
        futures::stream::pending::<Result<axum::response::sse::Event, std::convert::Infallible>>();
    axum::response::sse::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response()
}

struct PausableScenario {
    f: Fixture,
    home: PathBuf,
    sid_a: String,
    sid_b: String,
    service_a: PausablePeer,
    service_b: PausablePeer,
    /// 同步 `process_fact` 注入缝：默认不拦截，仅最终登记复核用例武装。
    process_fact_hold: Arc<ProcessFactHold>,
    _window_a: WindowProcess,
    _window_b: WindowProcess,
}

impl PausableScenario {
    async fn start(sid_a: &str, sid_b: &str, boot_a: &str, boot_b: &str) -> Self {
        let temp = tempfile::tempdir().expect("创建来源旋转 tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("创建来源旋转 home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("创建来源旋转项目目录");
        let project = project.canonicalize().expect("来源旋转项目目录 realpath");
        let directory = project.to_string_lossy().into_owned();

        let service_a = PausablePeer::start(
            "a",
            &directory,
            "来自旋转 A 服务的正文",
            FAKE_REGISTERED_PASSWORD,
        )
        .await;
        let service_b = PausablePeer::start(
            "b",
            &directory,
            "来自旋转 B 服务的正文",
            FAKE_EXPLICIT_PASSWORD,
        )
        .await;
        write_pausable_registration(&home, &service_a, FAKE_REGISTERED_PASSWORD, SERVICE_VERSION);

        let exe = fixture_executable();
        let window_a = WindowProcess::spawn(
            exe,
            &home,
            boot_a,
            sid_a,
            &directory,
            ServiceTarget::Ordinary {
                endpoint: service_a.endpoint().to_string(),
            },
        )
        .await;
        let window_b = WindowProcess::spawn(
            exe,
            &home,
            boot_b,
            sid_b,
            &directory,
            ServiceTarget::Explicit {
                endpoint: service_b.endpoint().to_string(),
                session_id: sid_b.to_string(),
            },
        )
        .await;
        window_a.wait_registration(&home).await;
        window_b.wait_registration(&home).await;

        let pid_a = window_a.pid();
        let pid_b = window_b.pid();
        let process_fact_hold = Arc::new(ProcessFactHold::new());
        let fact_hold = Arc::clone(&process_fact_hold);
        let process_fact: LiveProcessFact = Arc::new(move |pid: u32| {
            // 先把进程事实取出来再暂停：暂停本身不得改变复核结果，否则用例可能
            // 因 process_fact 变化而不是设备复核缺失变红/变绿。
            let fact = production_process_fact(pid);
            fact_hold.enter();
            fact
        });
        let state_file = home.join(".local/state/opencode/service.json");
        let sid_a_owned = sid_a.to_string();
        let sid_b_owned = sid_b.to_string();
        let build_sid_a = sid_a_owned.clone();
        let build_sid_b = sid_b_owned.clone();
        let f = Fixture::live(
            temp,
            DiscoveryInput {
                state_file,
                home: home.clone(),
            },
            process_fact,
            move |project| {
                vec![
                    session_with_pid(&build_sid_a, project, pid_a),
                    session_with_pid(&build_sid_b, project, pid_b),
                ]
            },
        );
        Self {
            f,
            home,
            sid_a: sid_a_owned,
            sid_b: sid_b_owned,
            service_a,
            service_b,
            process_fact_hold,
            _window_a: window_a,
            _window_b: window_b,
        }
    }

    /// 只改 A 的登记文件（同 id/pid/url），用于模拟同目标凭据/描述符换代。
    fn write_registration_a(&self, password: &str, version: &str) {
        write_pausable_registration(&self.home, &self.service_a, password, version);
    }
}

fn write_pausable_registration(home: &Path, service: &PausablePeer, password: &str, version: &str) {
    let state_file = home.join(".local/state/opencode/service.json");
    std::fs::create_dir_all(state_file.parent().expect("登记文件父目录")).expect("创建登记目录");
    std::fs::write(
        &state_file,
        serde_json::json!({
            "id": SERVICE_A_ID,
            "version": version,
            "url": service.endpoint(),
            "pid": std::process::id(),
            "password": password,
        })
        .to_string(),
    )
    .expect("写来源旋转登记文件");
}

fn form_result_request(
    session_id: &str,
    form_id: &str,
    token: &str,
    cookie: &str,
) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/m/api/v1/opencode/forms/{form_id}?session_id={session_id}"
        ))
        .header("cookie", cookie)
        .header("x-opencode-expected-binding", token)
        .body(axum::body::Body::empty())
        .expect("构造表单结果请求")
}

async fn call_route(
    app: &axum::Router,
    request: axum::http::Request<axum::body::Body>,
) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.expect("调用生产路由");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读取响应体")
        .to_bytes();
    (
        status,
        String::from_utf8(bytes.to_vec()).expect("响应体必须是 UTF-8"),
    )
}

/// 撤权中的读只允许受控拒绝：非 2xx、403/404/409 错误壳，且不含正文/答案/凭据。
fn assert_revoked_read_has_no_payload(
    label: &str,
    status: StatusCode,
    body: &str,
    forbidden: &[&str],
) {
    assert!(
        !status.is_success(),
        "{label} 撤权后不得返回 2xx，实际 {status}: {body}"
    );
    assert!(
        status == StatusCode::FORBIDDEN
            || status == StatusCode::NOT_FOUND
            || status == StatusCode::CONFLICT,
        "{label} 只允许受控 403/404/409，实际 {status}: {body}"
    );
    assert!(
        body.is_empty() || body.contains("\"error\""),
        "{label} 只允许空体（gate 403 形状）或受控错误壳，实际：{body}"
    );
    for value in forbidden.iter().copied() {
        assert!(
            !body.contains(value),
            "{label} 回执不得包含 {value:?}：{body}"
        );
    }
}

async fn wait_pausable_event_upstream(peer: &PausablePeer, label: &str, at_least: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while peer.event_connects() < at_least {
        if Instant::now() >= deadline {
            panic!(
                "{label} 服务未在 20s 内建立第 {at_least} 条 /api/event 连接（实际 {}）",
                peer.event_connects()
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn parse_json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("响应不是 JSON: {error}: {text}"))
}

fn events_uri(session_id: &str, token: &str) -> String {
    format!("/m/api/v1/opencode/events?session_id={session_id}&expected_binding_token={token}")
}

fn binding_token(view: &serde_json::Value) -> String {
    view["bindingToken"]
        .as_str()
        .unwrap_or_else(|| panic!("view 必须带 bindingToken：{view}"))
        .to_string()
}

async fn view_until_ready(
    f: &Fixture,
    home: &Path,
    session_id: &str,
    cookie: &str,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        collect_once_in_for_tests(home).await;
        let response = f
            .app
            .clone()
            .oneshot(opencode_http::req(
                "GET",
                &format!("/m/api/v1/opencode/view?session_id={session_id}"),
                Some(cookie),
                None,
            ))
            .await
            .expect("调用 Windows 原生 view 路由");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("读取 view 响应体")
            .to_bytes();
        let text = String::from_utf8(bytes.to_vec()).expect("view 响应体必须是 UTF-8");
        if status == StatusCode::OK {
            return parse_json(&text);
        }
        if Instant::now() >= deadline {
            panic!("会话 {session_id} 的 Windows 原生 view 未在 20s 内就绪；最后响应：{status}: {text}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_registry_absent(f: &Fixture, device: &str, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.state.sse_registry.has(device) {
        if Instant::now() >= deadline {
            panic!("{label}：设备 {device} 的 SSE 注册未在 5s 内清理");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_event_upstream(service: &ServicePeer, label: &str, at_least: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while service.event_connects() < at_least {
        if Instant::now() >= deadline {
            panic!(
                "{label} 服务未在 20s 内建立第 {at_least} 条 /api/event 连接（实际 {}）",
                service.event_connects()
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// 持锁窗口内等待共享修订槽发布出严格大于基线的一版修订。
///
/// 这是“竞争窗口的补读已经发布”的确定性信号：只查已提交槽，不触发补读、
/// 不取 DeviceStore。不能用“旧流已关闭”代替——旧流还有 1s 设备复核 timer，
/// 先于发布关闭也会通过；也不能等锁释放后再从见证订阅读——锁外完成的补读
/// 同样会推进修订，造成假绿。
async fn wait_shared_revision_above(
    f: &Fixture,
    session_id: &str,
    token: &str,
    baseline: u64,
    label: &str,
) -> u64 {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(revision) = f
            .state
            .opencode_native
            .windows_read_revision_for_tests(session_id, token)
        {
            if revision > baseline {
                return revision;
            }
        }
        if Instant::now() >= deadline {
            let observed = f
                .state
                .opencode_native
                .windows_read_revision_for_tests(session_id, token)
                .map_or_else(|| "缺失".to_string(), |revision| revision.to_string());
            panic!(
                "{label}：共享修订槽在 {}s 内没有超过基线 {baseline}（当前 {observed}），竞争窗口的补读未发布",
                WAIT.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 生产 `/opencode/events` 的最小读取器：按空行切帧，只认 `event: revision`。
struct RevisionStream {
    stream: BodyDataStream,
    buffer: String,
}

impl RevisionStream {
    async fn open(f: &Fixture, session_id: &str, token: &str, cookie: &str) -> Self {
        let response = f
            .app
            .clone()
            .oneshot(opencode_http::req(
                "GET",
                &events_uri(session_id, token),
                Some(cookie),
                None,
            ))
            .await
            .expect("调用 Windows 原生 events 路由");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Windows 原生 events 必须 200：{session_id}"
        );
        Self::from_response(response, session_id)
    }

    fn from_response(response: axum::response::Response, session_id: &str) -> Self {
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            content_type.starts_with("text/event-stream"),
            "Windows 原生 events 必须返回 SSE：{session_id}: {content_type}"
        );
        Self {
            stream: response.into_body().into_data_stream(),
            buffer: String::new(),
        }
    }

    async fn next_revision(&mut self) -> Result<u64, String> {
        loop {
            while let Some(frame) = self.take_frame() {
                if let Some(revision) = revision_event(&frame) {
                    return Ok(revision);
                }
            }
            match self.stream.next().await {
                Some(Ok(chunk)) => {
                    let text = String::from_utf8_lossy(chunk.as_ref()).replace('\r', "");
                    self.buffer.push_str(&text);
                }
                Some(Err(error)) => return Err(format!("读取 SSE 数据帧失败：{error}")),
                None => return Err("SSE 流在收到修订事件前结束".to_string()),
            }
        }
    }

    fn take_frame(&mut self) -> Option<String> {
        let end = self.buffer.find("\n\n")?;
        let frame = self.buffer[..end].to_string();
        self.buffer.drain(..end + 2);
        Some(frame)
    }
}

fn revision_event(frame: &str) -> Option<u64> {
    let mut event = None;
    let mut revision = None;
    for line in frame.lines() {
        if let Some(value) = line.strip_prefix("event:") {
            event = Some(value.trim());
        } else if let Some(value) = line.strip_prefix("data:") {
            revision = value.trim().parse::<u64>().ok();
        }
    }
    if event == Some("revision") {
        revision
    } else {
        None
    }
}

async fn await_revision(stream: &mut RevisionStream, context: &str) -> u64 {
    match tokio::time::timeout(Duration::from_secs(20), stream.next_revision()).await {
        Ok(Ok(revision)) => revision,
        Ok(Err(error)) => panic!("{context}：{error}"),
        Err(_) => panic!("{context}：20s 内未收到 revision 事件"),
    }
}

/// 已被撤权的流只允许「关闭且零 revision」；收到 revision 或长时间不关都算回归。
async fn assert_closed_without_revision(mut stream: RevisionStream, label: &str) {
    match tokio::time::timeout(Duration::from_secs(5), stream.next_revision()).await {
        Ok(Err(error)) if error.contains("结束") => {}
        Ok(Ok(revision)) => panic!("{label} 在撤权后仍收到 revision {revision}"),
        Ok(Err(error)) => panic!("{label} 读取失败但不是正常关闭：{error}"),
        Err(_) => panic!("{label} 在撤权后 5s 内未关闭"),
    }
}

/// Task4 SSE：DeviceStore 竞争窗口内已建流只允许「短暂关闭且零 revision」。
/// 超时不是普通失败，而是实现仍在连接锁上排队（阻塞交付）的 RED 证据。
async fn assert_sse_busy_closed_without_revision(mut stream: RevisionStream, label: &str) {
    match tokio::time::timeout(SSE_BUSY_CLOSE_WAIT, stream.next_revision()).await {
        Ok(Err(error)) if error.contains("结束") => {}
        Ok(Ok(revision)) => {
            panic!("{label} 在 DeviceStore 竞争期间仍向已建流发布 revision {revision}")
        }
        Ok(Err(error)) => panic!("{label} 读取失败但不是短暂正常关闭：{error}"),
        Err(_) => panic!(
            "{label} 在 {}s 内未短暂收尾（疑似阻塞在 DeviceStore 连接锁上，未选择终止本流）",
            SSE_BUSY_CLOSE_WAIT.as_secs()
        ),
    }
}

#[tokio::test]
async fn windows_native_sse_revoke_during_async_handshake_never_reaches_revoked_device() {
    let scenario = Scenario::start(
        "ses-win-revoke-handshake-a",
        "ses-win-revoke-handshake-b",
        "a1a1a1a1-a1a1-41a1-81a1-a1a1a1a1a1a1",
        "b2b2b2b2-b2b2-42b2-82b2-b2b2b2b2b2b2",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let _collector = start_collector(&scenario.home);
    let token_a = binding_token(&view_a);
    let token_b = binding_token(&view_b);

    // 对照：B 的 events 路径本身可用，排除「观察未就绪导致 409」的假绿。
    let mut control_b =
        RevisionStream::open(&scenario.f, &scenario.sid_b, &token_b, COOKIE_B).await;
    let control_revision = await_revision(&mut control_b, "B 对照首修订").await;
    assert_eq!(
        Some(control_revision),
        view_b["revision"].as_u64(),
        "B 对照流首个 revision 必须等于已发布视图修订"
    );
    drop(control_b);
    wait_registry_absent(&scenario.f, DEVICE_B, "B 对照流注销").await;

    let mut events_a = RevisionStream::open(&scenario.f, &scenario.sid_a, &token_a, COOKIE_A).await;
    let revision_a = await_revision(&mut events_a, "A 首修订").await;
    assert_eq!(
        Some(revision_a),
        view_a["revision"].as_u64(),
        "A 首个 revision 必须等于已发布视图修订"
    );
    // 断开上游前先确认 A 的事件泵已真实建连，否则「断开」可能发生在首连之前。
    wait_event_upstream(&scenario.service_a, "A", 1).await;

    // 从这里开始：B 的 events 请求已过 gate，卡在 resolve_windows_read_context 的异步握手。
    scenario.f.handshake_hold.arm();
    let _release_on_drop = HoldRelease(&scenario.f.handshake_hold);
    let b_task = tokio::spawn({
        let app = scenario.f.app.clone();
        let uri = events_uri(&scenario.sid_b, &token_b);
        async move {
            app.oneshot(opencode_http::req("GET", &uri, Some(COOKIE_B), None))
                .await
                .expect("调用 B events 路由")
        }
    });
    scenario
        .f
        .handshake_hold
        .wait_entered(Instant::now() + WAIT)
        .await;

    let revoked = scenario
        .f
        .state
        .store
        .with(|conn| revoke_device(conn, DEVICE_B))
        .expect("吊销内存设备 B");
    assert_eq!(revoked, 1, "B 必须由有效设备更新为 revoked");
    let closed = scenario.f.state.sse_registry.disconnect_device(DEVICE_B);
    scenario.f.handshake_hold.release();

    let response = tokio::time::timeout(WAIT, b_task)
        .await
        .expect("B 的 events 请求在撤权后 10s 内必须结束")
        .expect("B 的 events 请求任务不得 panic");
    let status = response.status();
    if status == StatusCode::OK {
        let stream = RevisionStream::from_response(response, &scenario.sid_b);
        assert_closed_without_revision(stream, "握手期被撤权的 B").await;
    } else {
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::CONFLICT,
            "握手期被撤权的 B 只允许 200（随即关闭）或 403/409 受控拒绝，实际 {status}"
        );
        let _ = response.into_body().collect().await;
    }
    assert!(
        !scenario.f.state.sse_registry.has(DEVICE_B),
        "被撤设备 B 不得残留 SSE 注册（disconnect 返回 {closed}）"
    );

    // 另一设备继续：A 的上游断流后重连并补读新正文，必须收到更大的 revision。
    scenario.service_a.disconnect_event_stream();
    scenario
        .service_a
        .append_user_message("msg-a-after-b-revoke", "B 撤权后 A 继续增长");
    wait_event_upstream(&scenario.service_a, "A", 2).await;
    let revision_a_after = await_revision(&mut events_a, "B 撤权后的 A 修订").await;
    assert!(
        revision_a_after > revision_a,
        "B 撤权不得让 A 停流或停更：{revision_a} -> {revision_a_after}"
    );
}

#[tokio::test]
async fn windows_native_sse_revoke_after_stream_established_closes_only_revoked_device() {
    let scenario = Scenario::start(
        "ses-win-revoke-established-a",
        "ses-win-revoke-established-b",
        "c3c3c3c3-c3c3-43c3-83c3-c3c3c3c3c3c3",
        "d4d4d4d4-d4d4-44d4-84d4-d4d4d4d4d4d4",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let _collector = start_collector(&scenario.home);
    let token_a = binding_token(&view_a);
    let token_b = binding_token(&view_b);

    let mut events_a = RevisionStream::open(&scenario.f, &scenario.sid_a, &token_a, COOKIE_A).await;
    let mut events_b = RevisionStream::open(&scenario.f, &scenario.sid_b, &token_b, COOKIE_B).await;
    let revision_a = await_revision(&mut events_a, "A 首修订").await;
    let revision_b = await_revision(&mut events_b, "B 首修订").await;
    assert_eq!(Some(revision_a), view_a["revision"].as_u64());
    assert_eq!(Some(revision_b), view_b["revision"].as_u64());
    // 撤 B 后 A 要继续，先确认 A 的事件泵已真实建连。
    wait_event_upstream(&scenario.service_a, "A", 1).await;

    let revoked = scenario
        .f
        .state
        .store
        .with(|conn| revoke_device(conn, DEVICE_B))
        .expect("吊销内存设备 B");
    assert_eq!(revoked, 1, "B 必须由有效设备更新为 revoked");
    let closed = scenario.f.state.sse_registry.disconnect_device(DEVICE_B);
    assert_eq!(closed, 1, "已建流 B 必须恰好有一条注册连接");

    assert_closed_without_revision(events_b, "已建流被撤权的 B").await;
    assert!(
        !scenario.f.state.sse_registry.has(DEVICE_B),
        "已建流 B 撤权后不得残留 SSE 注册"
    );

    // 另一设备继续：撤 B 不能关闭 A，也不能阻止 A 的下一次修订。
    scenario.service_a.disconnect_event_stream();
    scenario
        .service_a
        .append_user_message("msg-a-after-established-revoke", "已建流撤权后 A 继续增长");
    wait_event_upstream(&scenario.service_a, "A", 2).await;
    let revision_a_after = await_revision(&mut events_a, "B 已建流撤权后的 A 修订").await;
    assert!(
        revision_a_after > revision_a,
        "B 已建流撤权不得让 A 停流或停更：{revision_a} -> {revision_a_after}"
    );
}

/// SSE 补读的修订失效：SSE 建连触发的真实 REST 补读已经读完（停在最后一次
/// inbox 应答）时，同一 RuntimeKey/端点只旋转登记凭据。放行后：
/// * A 的 SSE 不得送出旧来源修订（来源复核失败即断流）；
/// * 共用发布复核必须拒绝旧来源快照——用“与事件泵共用窗口读锁的 view 探针”
///   作为“第一次补读已经收尾”的确定性信号，再用同一 token 的当前修订做强断言；
/// * 另一来源 B 在旋转期间照常正读并推进自己的独立修订（不重复 Task4 的重连路径）。
///
/// 为什么不能靠第二次 SSE 补读收尾：流被来源旋转关闭后 entry 已无订阅者，
/// `refresh_windows_watched` 只刷新有接收者的条目，不会再触发补读。这里改为
/// 让 view 探针排队在同一窗口读锁上：泵释放锁即发布复核已返回；探针随后用
/// 旋转凭据发现服务，peers 记录到该请求即发出确定性信号。
///
/// 被暂停补读读到的 A 正文与已发布快照不同；`refresh_windows_watched` 的发布
/// 又是“内容未变不推修订”。因此只有让旧补读真的发布，修订才会前进——这让
/// “未被发布”成为可观测断言，而不是只看 SSE 断流。
#[tokio::test]
async fn windows_sse_catchup_paused_read_cannot_publish_after_same_source_rotation() {
    let scenario = PausableScenario::start(
        "ses-win-rotate-catchup-a",
        "ses-win-rotate-catchup-b",
        "e5e5e5e5-e5e5-45e5-85e5-e5e5e5e5e5e5",
        "f6f6f6f6-f6f6-46f6-86f6-f6f6f6f6f6f6",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let _collector = start_collector(&scenario.home);
    let token_a = binding_token(&view_a);
    let token_b = binding_token(&view_b);
    let published_a = view_a["revision"].as_u64().expect("A 视图必须带 revision");
    let published_b = view_b["revision"].as_u64().expect("B 视图必须带 revision");
    assert!(
        !view_a.to_string().contains(FAKE_REGISTERED_PASSWORD)
            && !view_a.to_string().contains(ROTATED_SERVICE_A_PASSWORD),
        "视图序列化不得记录服务凭据"
    );

    // 让下一次补读读到与已发布快照不同的正文：若旧补读被错误发布，修订必然前进。
    scenario
        .service_a
        .append_user_message("msg-a-rotation-window", "旋转窗口内到达的 A 正文");

    // 先武装 hold 再建立 SSE：建连后的第一次真实补读就会停在最后一次读（inbox）。
    let first_hold = scenario.service_a.arm_inbox_hold();
    let _release_on_drop = PausableRelease(Arc::clone(&first_hold));
    let mut events_a = RevisionStream::open(&scenario.f, &scenario.sid_a, &token_a, COOKIE_A).await;
    let revision_a = await_revision(&mut events_a, "A 当前修订").await;
    assert_eq!(revision_a, published_a, "SSE 订阅必须先交出已发布修订");
    tokio::time::timeout(WAIT, first_hold.started.notified())
        .await
        .expect("A 的 SSE 建连补读未在 20s 内停到被暂停的 inbox 读");
    wait_pausable_event_upstream(&scenario.service_a, "A", 1).await;

    // B 作为对照来源：初始补读内容未变，不发布新修订，流保持当前修订。
    let mut events_b = RevisionStream::open(&scenario.f, &scenario.sid_b, &token_b, COOKIE_B).await;
    let revision_b = await_revision(&mut events_b, "B 当前修订").await;
    assert_eq!(
        revision_b, published_b,
        "B 的初始 SSE 订阅必须先交出已发布修订"
    );

    // 在 A 的补读“已读新正文、未发布”的窗口里旋转同一目标的登记凭据。
    // listener 仍只接受旧凭据，所以过期只能由发布侧来源复核发现，不会被 401 掩盖。
    scenario.write_registration_a(ROTATED_SERVICE_A_PASSWORD, SERVICE_VERSION);

    // 另一来源 B 在 A 换代期间继续：用 B 的独立正读推进自己的 revision。
    // 不重复 Task4 的“上游断流重连”路径；本夹具的 /api/event 只保持打开，
    // 不提供 live 断流（support 的 watch 计数/订阅之间没有就绪信号，快速测试
    // 会丢断开：review 现场 B 20s 仅 1 条 /api/event）。
    scenario
        .service_b
        .append_user_message("msg-b-after-a-rotation", "A 旋转期间 B 继续增长");
    let view_b_after =
        view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let revision_b_after_view = view_b_after["revision"]
        .as_u64()
        .expect("B 正读必须带 revision");
    assert!(
        revision_b_after_view > published_b,
        "A 的来源旋转不得让 B 停更：B 正读修订必须前进（{published_b} -> {revision_b_after_view}）"
    );
    assert!(
        view_b_after.to_string().contains("A 旋转期间 B 继续增长"),
        "B 正读必须包含自己的新正文：{view_b_after}"
    );
    let revision_b_after = await_revision(&mut events_b, "A 旋转期间的 B 独立修订").await;
    assert_eq!(
        revision_b_after, revision_b_after_view,
        "B 的 SSE 独立修订必须与 B 正读一致"
    );

    // 用一条“旋转凭据”的 view 探针作为确定性收尾信号：
    // * view 与事件泵共用同一窗口读锁；锁只在泵完成 refresh（含发布复核）后释放；
    // * 拿到锁后，view 会用旋转后的凭据发起发现请求，peers 识别后 401 并通知测试。
    // 因此“收到旋转凭据请求” ⇒ 被暂停的补读已经完成发布复核。
    // 先武装 401 识别再放行 hold，避免探针在识别武装前就发出请求。
    scenario
        .service_a
        .arm_rotated_password(ROTATED_SERVICE_A_PASSWORD);
    let probe_app = scenario.f.app.clone();
    let probe_uri = format!("/m/api/v1/opencode/view?session_id={}", scenario.sid_a);
    let probe = tokio::spawn(async move {
        probe_app
            .oneshot(opencode_http::req("GET", &probe_uri, Some(COOKIE_A), None))
            .await
            .expect("调用旋转期 view 探针")
    });

    // 放行被暂停的补读：来源已不在当前，发布复核必须拒绝它；SSE 亦不得送出旧修订。
    first_hold.release();
    scenario
        .service_a
        .wait_rotated_auth_seen("旋转期 view 探针")
        .await;
    let probe_response = tokio::time::timeout(WAIT, probe)
        .await
        .expect("旋转期 view 探针必须在收尾后返回")
        .expect("旋转期 view 探针任务不得 panic");
    assert_eq!(
        probe_response.status(),
        StatusCode::FORBIDDEN,
        "旋转后的 view 必须以精确 403 受控拒绝（OC_UNAUTHORIZED；读锁释放即证明发布复核已返回）"
    );
    let _ = probe_response.into_body().collect().await;
    assert_closed_without_revision(events_a, "同来源旋转后被暂停的 A 补读流").await;

    // 此时第一次补读的发布复核已确定完成；恢复原登记并用同一 token 读取当前修订。
    // 若旧补读曾错误发布（正文与已发布快照不同），entry revision 必然已大于 published_a。
    scenario.service_a.disarm_rotated_password();
    scenario.write_registration_a(FAKE_REGISTERED_PASSWORD, SERVICE_VERSION);
    let mut events_a_again =
        RevisionStream::open(&scenario.f, &scenario.sid_a, &token_a, COOKIE_A).await;
    let revision_again = await_revision(&mut events_a_again, "恢复登记后的 A 当前修订").await;
    assert_eq!(
        revision_again, revision_a,
        "旋转期间被暂停的 SSE 补读不得发布修订：{revision_a} -> {revision_again}"
    );

    assert_eq!(scenario.service_a.writes(), 0, "A 服务不得收到非 GET 请求");
    assert_eq!(scenario.service_b.writes(), 0, "B 服务不得收到非 GET 请求");
    assert!(
        scenario.service_a.requests() > 0 && scenario.service_b.requests() > 0,
        "两个来源都必须真实收到读取请求"
    );
    assert!(
        !scenario
            .service_a
            .paths()
            .iter()
            .any(|path| path.contains(FAKE_REGISTERED_PASSWORD)
                || path.contains(ROTATED_SERVICE_A_PASSWORD)),
        "测试记录只允许方法/路径，不得记录凭据"
    );
}

/// 表单结果读的修订失效：detail 应答被真实暂停时旋转同一来源的登记凭据。
/// 表单结果**不经过**共用发布（`commit_windows`），因此它只能靠返回前的显式
/// “订阅仍属于当前来源”复核兜底；放行后必须是受控 404，不能把旧答案当结果。
/// 另一来源 B 在 A 旋转期间仍能读到自己的表单结果。
#[tokio::test]
async fn windows_form_result_paused_read_invalidated_after_same_source_rotation() {
    let scenario = PausableScenario::start(
        "ses-win-rotate-form-a",
        "ses-win-rotate-form-b",
        "a7a7a7a7-a7a7-47a7-87a7-a7a7a7a7a7a7",
        "b8b8b8b8-b8b8-48b8-88b8-b8b8b8b8b8b8",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let _collector = start_collector(&scenario.home);
    let token_a = binding_token(&view_a);
    let token_b = binding_token(&view_b);

    // 正例对照：旋转前同一路由必须能读到官方答案，排除夹具 404 造成的假绿。
    let (status, body) = call_route(
        &scenario.f.app,
        form_result_request(&scenario.sid_a, "frm-test", &token_a, COOKIE_A),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "旋转前 A 表单结果必须可读：{body}");
    assert!(
        body.contains(FORM_ANSWER_TEXT),
        "旋转前 A 表单结果必须带回官方答案：{body}"
    );

    // 真实暂停 A 的 detail 应答；此时结果尚未返回，登记即将换代。
    let hold_a = scenario.service_a.arm_form_detail_hold();
    let _release_on_drop = PausableRelease(Arc::clone(&hold_a));
    let app = scenario.f.app.clone();
    let sid_a = scenario.sid_a.clone();
    let pending_a = tokio::spawn(async move {
        app.oneshot(form_result_request(&sid_a, "frm-test", &token_a, COOKIE_A))
            .await
            .expect("调用 A 表单结果路由")
    });
    tokio::time::timeout(WAIT, hold_a.started.notified())
        .await
        .expect("A 的表单结果读未在 20s 内停到被暂停的 detail 读");

    scenario.write_registration_a(ROTATED_SERVICE_A_PASSWORD, SERVICE_VERSION);

    // 另一来源 B 继续：A 的旋转不得影响 B 自己的表单结果。
    let (status_b, body_b) = call_route(
        &scenario.f.app,
        form_result_request(&scenario.sid_b, "frm-test", &token_b, COOKIE_B),
    )
    .await;
    assert_eq!(
        status_b,
        StatusCode::OK,
        "A 的来源旋转不得影响 B 表单结果：{body_b}"
    );
    assert!(
        body_b.contains(FORM_ANSWER_TEXT),
        "B 必须继续返回自己的官方答案：{body_b}"
    );
    assert!(
        !body_b.contains(FAKE_REGISTERED_PASSWORD)
            && !body_b.contains(ROTATED_SERVICE_A_PASSWORD)
            && !body_b.contains(FAKE_EXPLICIT_PASSWORD),
        "表单结果回执不得记录凭据：{body_b}"
    );

    hold_a.release();
    let response_a = tokio::time::timeout(WAIT, pending_a)
        .await
        .expect("被暂停的 A 表单结果必须在放行后收尾")
        .expect("A 表单结果任务不得 panic");
    let status_a = response_a.status();
    let bytes = response_a
        .into_body()
        .collect()
        .await
        .expect("读取 A 表单结果响应体")
        .to_bytes();
    let body_a = String::from_utf8(bytes.to_vec()).expect("表单结果响应体必须是 UTF-8");
    assert_eq!(
        status_a,
        StatusCode::NOT_FOUND,
        "来源旋转后旧表单结果必须失效，实际 {status_a}: {body_a}"
    );
    assert!(
        body_a.contains("form_not_found"),
        "失效必须是受控 404（form_not_found），不得升级为 500 或 200：{body_a}"
    );
    assert!(
        !body_a.contains(FORM_ANSWER_TEXT),
        "失效回执不得泄露旧答案：{body_a}"
    );
    assert!(
        !body_a.contains(FAKE_REGISTERED_PASSWORD) && !body_a.contains(ROTATED_SERVICE_A_PASSWORD),
        "失效回执不得记录凭据：{body_a}"
    );

    let detail_path_a = format!("GET /api/session/{}/form/frm-test", scenario.sid_a);
    assert!(
        scenario.service_a.path_count(&detail_path_a) >= 2,
        "正例与暂停例都必须真实读取 detail：{:?}",
        scenario.service_a.paths()
    );
    assert_eq!(scenario.service_a.writes(), 0, "A 服务不得收到非 GET 请求");
    assert_eq!(scenario.service_b.writes(), 0, "B 服务不得收到非 GET 请求");
}

/// Task 3 review 回归：`/opencode/view` 的上游读取被真实暂停时撤权。
///
/// 旧实现只在 gate 入口校验设备；暂停期间设备被吊销后，仍会把刚读到的快照
/// 发布为共享修订并回给被撤设备。本用例以另一台有效设备 B 读取同一窗口的
/// revision 作为共享视图观测，并用「暂停后移除消息、恢复已发布来源」的方式，
/// 让任何错误发布都变成确定性的修订前进。
#[tokio::test]
async fn windows_view_paused_upstream_revoke_returns_no_body_and_keeps_shared_revision() {
    let scenario = PausableScenario::start(
        "ses-win-revoke-view-mid-a",
        "ses-win-revoke-view-mid-b",
        "a1b2c3d4-a1b2-41c3-81d4-a1b2c3d4e5f6",
        "b2c3d4e5-b2c3-42d4-82e5-b2c3d4e5f6a7",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let published_revision = view_a["revision"].as_u64().expect("A 视图必须带 revision");
    // 正对照：另一台有效设备 B 读同一窗口，必须先看到同一个共享修订。
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    assert_eq!(
        view_b["revision"].as_u64(),
        Some(published_revision),
        "B 正对照必须看到与 A 相同的共享修订"
    );

    // 让暂停中的 read 读到与已发布快照不同的内容；若它被错误发布，修订必前进。
    scenario
        .service_a
        .append_user_message("msg-view-revoke-paused", VIEW_REVOKE_BODY);
    collect_once_in_for_tests(&scenario.home).await;
    let hold = scenario.service_a.arm_inbox_hold();
    let _release_on_drop = PausableRelease(Arc::clone(&hold));
    let app = scenario.f.app.clone();
    let sid_a = scenario.sid_a.clone();
    let pending_a = tokio::spawn(async move {
        app.oneshot(opencode_http::req(
            "GET",
            &format!("/m/api/v1/opencode/view?session_id={sid_a}"),
            Some(COOKIE_A),
            None,
        ))
        .await
        .expect("调用 A 的 Windows 原生 view 路由")
    });
    tokio::time::timeout(WAIT, hold.started.notified())
        .await
        .expect("A 的 view 未在 20s 内停到被暂停的 inbox 读");
    let inbox_path_a = format!("GET /api/session/{}/inbox", scenario.sid_a);
    assert!(
        scenario.service_a.path_count(&inbox_path_a) >= 1,
        "暂停点必须是真实 upstream inbox 读：{:?}",
        scenario.service_a.paths()
    );

    // 旧快照已经包含 transient 正文；把来源恢复为已发布状态，制造可观测差异。
    scenario
        .service_a
        .remove_user_message("msg-view-revoke-paused");
    let revoked = scenario
        .f
        .state
        .store
        .with(|conn| revoke_device(conn, DEVICE_A))
        .expect("吊销内存设备 A");
    assert_eq!(revoked, 1, "A 必须由有效设备更新为 revoked");
    hold.release();

    let response_a = tokio::time::timeout(WAIT, pending_a)
        .await
        .expect("被暂停的 A view 必须在放行后收尾")
        .expect("A view 任务不得 panic");
    let status_a = response_a.status();
    let bytes = response_a
        .into_body()
        .collect()
        .await
        .expect("读取 A view 响应体")
        .to_bytes();
    let body_a = String::from_utf8(bytes.to_vec()).expect("view 响应体必须是 UTF-8");

    // 另一台有效设备 B 读同一窗口：既证明 B 不受影响，也观测共享修订是否被推进。
    let after_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    let after_revision = after_b["revision"].as_u64().expect("B 视图必须带 revision");

    assert_revoked_read_has_no_payload(
        "A 的暂停 view",
        status_a,
        &body_a,
        &[VIEW_REVOKE_BODY, FAKE_REGISTERED_PASSWORD],
    );
    assert!(
        !body_a.contains("\"messages\"") && !body_a.contains("\"bindingToken\""),
        "撤权回执不得携带视图正文/绑定令牌：{body_a}"
    );
    assert_eq!(
        after_revision, published_revision,
        "撤权中的 view 不得推进共享视图：{published_revision} -> {after_revision}"
    );
    assert!(
        !after_b.to_string().contains(VIEW_REVOKE_BODY),
        "撤销的 transient 正文不得留在共享视图：{after_b}"
    );
}

/// Task 4 review 回归：view 的上游读取结束后，`commit_windows` 的最终登记复核
/// （`discover -> process_fact`）被暂停时吊销设备。
///
/// 本用例用 `process_fact` 注入缝跳过逐窗准入取证的登记复核，停住提交侧
/// 的最终登记复核；吊销 A 后放行，以 B 读到的共享修订断言不前进。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_view_revoke_during_final_registration_recheck_keeps_shared_revision() {
    let scenario = PausableScenario::start(
        "ses-win-revoke-final-recheck-a",
        "ses-win-revoke-final-recheck-b",
        "e5f6a7b8-e5f6-45a7-86b8-e5f6a7b8c9d0",
        "f6a7b8c9-f6a7-46b8-87c9-f6a7b8c9d0e1",
    )
    .await;

    let first_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let first_revision = first_a["revision"].as_u64().expect("A 视图必须带 revision");
    // 正对照：另一台有效设备 B 读同一窗口，必须先看到同一个共享修订。
    let first_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    assert_eq!(
        first_b["revision"].as_u64(),
        Some(first_revision),
        "B 正对照必须看到与 A 相同的共享修订"
    );

    // 先推进一次基线，让共享修订 > 1：即使错误发布后来源槽被重置成 revision=1，
    // 也不会与基线相等，避免“重置恰好等于初始修订”的假绿。
    scenario
        .service_a
        .append_user_message("msg-view-final-recheck-baseline", "已发布的基线正文");
    collect_once_in_for_tests(&scenario.home).await;
    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let published_revision = view_a["revision"].as_u64().expect("A 视图必须带 revision");
    assert!(
        published_revision > first_revision,
        "基线正文必须推进共享修订：{first_revision} -> {published_revision}"
    );
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    assert_eq!(
        view_b["revision"].as_u64(),
        Some(published_revision),
        "B 正对照必须看到与 A 相同的共享修订"
    );

    // 让暂停中的读读到与已发布快照不同的内容；若它被错误发布，修订必前进。
    scenario
        .service_a
        .append_user_message("msg-view-final-recheck", VIEW_REVOKE_BODY);
    collect_once_in_for_tests(&scenario.home).await;

    let inbox_hold = scenario.service_a.arm_inbox_hold();
    let _release_inbox = PausableRelease(Arc::clone(&inbox_hold));
    let app = scenario.f.app.clone();
    let sid_a = scenario.sid_a.clone();
    let pending_a = tokio::spawn(async move {
        app.oneshot(opencode_http::req(
            "GET",
            &format!("/m/api/v1/opencode/view?session_id={sid_a}"),
            Some(COOKIE_A),
            None,
        ))
        .await
        .expect("调用 A 的 Windows 原生 view 路由")
    });
    tokio::time::timeout(WAIT, inbox_hold.started.notified())
        .await
        .expect("A 的 view 未在有界等待内停到被暂停的 inbox 读");
    let inbox_path_a = format!("GET /api/session/{}/inbox", scenario.sid_a);
    assert!(
        scenario.service_a.path_count(&inbox_path_a) >= 1,
        "暂停点必须是真实 upstream inbox 读：{:?}",
        scenario.service_a.paths()
    );

    // inbox 是正文 refresh 的最后一条读。之后准入取证先读 OpenAPI 并做一次
    // descriptor 终验，闸门跳过该次 process_fact，暂停后续 commit 的终验。
    scenario.process_fact_hold.arm();
    let _release_fact = ProcessFactRelease(scenario.process_fact_hold.as_ref());

    // 把来源恢复为已发布状态，制造可观测差异。
    scenario
        .service_a
        .remove_user_message("msg-view-final-recheck");
    // 快照此时的上游请求数；放行 inbox 后到最终登记复核之间不允许再有上游读。
    let requests_before_release = scenario.service_a.requests();
    let paths_before_release = scenario.service_a.paths().len();
    inbox_hold.release();

    tokio::time::timeout(
        WAIT,
        scenario
            .process_fact_hold
            .wait_entered("A 的 view 最终登记复核"),
    )
    .await
    .unwrap_or_else(|_| panic!("A 的 view 最终登记复核未在有界等待内进入 process_fact 注入缝"));
    // P3 逐窗准入取证读一次 OpenAPI；后续暂停在 commit 的登记终验。
    assert_eq!(
        &scenario.service_a.paths()[paths_before_release..],
        &["GET /openapi.json"],
        "最终登记复核前只能新增一次逐窗准入取证"
    );
    assert_eq!(requests_before_release, 40);
    assert_eq!(scenario.service_a.requests(), 41);

    // 最终登记复核已停住：吊销 A，再放行复核，让旧快照有机会（错误地）发布。
    let revoked = scenario
        .f
        .state
        .store
        .with(|conn| revoke_device(conn, DEVICE_A))
        .expect("吊销内存设备 A");
    assert_eq!(revoked, 1, "A 必须由有效设备更新为 revoked");
    scenario.process_fact_hold.release();
    scenario
        .process_fact_hold
        .assert_not_timed_out("A 的最终登记复核");

    let response_a = tokio::time::timeout(WAIT, pending_a)
        .await
        .expect("被暂停的 A view 必须在放行后收尾")
        .expect("A view 任务不得 panic");
    let status_a = response_a.status();
    let bytes = response_a
        .into_body()
        .collect()
        .await
        .expect("读取 A view 响应体")
        .to_bytes();
    let body_a = String::from_utf8(bytes.to_vec()).expect("view 响应体必须是 UTF-8");

    // 另一台有效设备 B 读同一窗口：既证明 B 不受影响，也观测共享修订是否被推进。
    let after_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    let after_revision = after_b["revision"].as_u64().expect("B 视图必须带 revision");

    assert_revoked_read_has_no_payload(
        "A 的最终登记复核窗口 view",
        status_a,
        &body_a,
        &[VIEW_REVOKE_BODY, FAKE_REGISTERED_PASSWORD],
    );
    assert!(
        !body_a.contains("\"messages\"") && !body_a.contains("\"bindingToken\""),
        "撤权回执不得携带视图正文/绑定令牌：{body_a}"
    );
    assert_eq!(
        after_revision, published_revision,
        "最终登记复核期间被吊销的 view 不得推进共享视图：{published_revision} -> {after_revision}"
    );
    assert!(
        !after_b.to_string().contains(VIEW_REVOKE_BODY),
        "撤销的 transient 正文不得留在共享视图：{after_b}"
    );
}

/// Task 4 最终审查回归（DeviceStore 排队 + 来源旋转）。
///
/// `commit_windows_for_device` 的最终登记复核（`discover -> process_fact`）通过后，
/// 若请求在 DeviceStore 连接锁上排队，排队期间登记凭据可以被旋转；放行后旧快照
/// 仍会发布成共享修订——设备校验只证明“设备仍有效”，不证明“来源仍是当前来源”。
///
/// 确定性时序：复用 `ProcessFactHold` 把最终登记复核停住；确认进入后由独立线程
/// 占住 DeviceStore 连接锁（提交发布与吊销共用的一把锁），再放行复核、轮换 A 的
/// 登记凭据。连接锁在请求收尾前**始终**被测试线程占用：提交只接受**即时**设备锁，
/// 取不到必须以 503 `OC_READ_BUSY` 受控拒绝，绝不能在锁上排队后发布。断言：
/// * A 的 view 在锁仍被占用时以精确 503/`OC_READ_BUSY` 收尾（有界等待，不是 sleep
///   竞速），不回显暂停期间的正文或凭据；
/// * B 读同一窗口的共享修订不前进，旧正文不留在共享视图；
/// * 另一来源 B 仍可读，且自己的修订照常推进；
/// * 两个服务都只收到 GET。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_view_device_store_contention_after_registration_recheck_never_publishes_stale_view(
) {
    let scenario = PausableScenario::start(
        "ses-win-lock-rotate-a",
        "ses-win-lock-rotate-b",
        "c1d2e3f4-c1d2-43e4-84f5-c1d2e3f4a5b6",
        "d2e3f4a5-d2e3-44f5-85a6-d2e3f4a5b6c7",
    )
    .await;

    // 基线：A 的窗口先发布一版；另一来源 B 也先确认可读。
    let first_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let first_revision = first_a["revision"].as_u64().expect("A 视图必须带 revision");
    let first_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let b_published = first_b["revision"].as_u64().expect("B 视图必须带 revision");

    // 推进一次 A 基线，确保错误发布会留下可观测的修订差，而不会被初始修订掩盖。
    scenario
        .service_a
        .append_user_message("msg-lock-rotate-baseline", "锁等待前的基线正文");
    collect_once_in_for_tests(&scenario.home).await;
    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let published_revision = view_a["revision"].as_u64().expect("A 视图必须带 revision");
    assert!(
        published_revision > first_revision,
        "基线正文必须推进共享修订：{first_revision} -> {published_revision}"
    );
    // 正对照：同一窗口的共享修订必须对另一台有效设备 B 可见。
    let shared_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    assert_eq!(
        shared_b["revision"].as_u64(),
        Some(published_revision),
        "B 正对照必须看到与 A 相同的共享修订"
    );

    // 让暂停中的读读到与已发布快照不同的内容；若它被错误发布，修订必前进。
    scenario
        .service_a
        .append_user_message("msg-lock-rotate-stale", LOCK_WAIT_ROTATE_BODY);
    collect_once_in_for_tests(&scenario.home).await;

    // inbox 是 refresh 的最后一条上游读；暂停它即可确定“正文已读、尚未发布”。
    let inbox_hold = scenario.service_a.arm_inbox_hold();
    let _release_inbox = PausableRelease(Arc::clone(&inbox_hold));
    let app = scenario.f.app.clone();
    let sid_a = scenario.sid_a.clone();
    // 响应用 std 通道回传：有界等待走 OS 时钟（recv_timeout），不依赖 tokio
    // timer；handler 若同步阻塞在连接锁上，也不会拖住“是否按时收尾”的判据。
    let (response_tx, response_rx) = std::sync::mpsc::channel();
    let pending_a = tokio::spawn(async move {
        let response = app
            .oneshot(opencode_http::req(
                "GET",
                &format!("/m/api/v1/opencode/view?session_id={sid_a}"),
                Some(COOKIE_A),
                None,
            ))
            .await
            .expect("调用 A 的 Windows 原生 view 路由");
        let _ = response_tx.send(response);
    });
    tokio::time::timeout(WAIT, inbox_hold.started.notified())
        .await
        .expect("A 的 view 未在 20s 内停到被暂停的 inbox 读");
    let inbox_path_a = format!("GET /api/session/{}/inbox", scenario.sid_a);
    assert!(
        scenario.service_a.path_count(&inbox_path_a) >= 1,
        "暂停点必须是真实 upstream inbox 读：{:?}",
        scenario.service_a.paths()
    );

    // inbox 是正文 refresh 的最后一条读。之后准入取证先读 OpenAPI 并做一次
    // descriptor 终验，闸门跳过该次 process_fact，暂停后续 commit 的终验。
    scenario.process_fact_hold.arm();
    let _release_fact = ProcessFactRelease(scenario.process_fact_hold.as_ref());

    // 把来源恢复为已发布状态，制造可观测差异。
    scenario
        .service_a
        .remove_user_message("msg-lock-rotate-stale");
    let requests_before_release = scenario.service_a.requests();
    let paths_before_release = scenario.service_a.paths().len();
    inbox_hold.release();

    tokio::time::timeout(
        WAIT,
        scenario
            .process_fact_hold
            .wait_entered("A 的 view 最终登记复核"),
    )
    .await
    .unwrap_or_else(|_| panic!("A 的 view 最终登记复核未在有界等待内进入 process_fact 注入缝"));
    // P3 逐窗准入取证读一次 OpenAPI；后续暂停在 commit 的登记终验。
    assert_eq!(
        &scenario.service_a.paths()[paths_before_release..],
        &["GET /openapi.json"],
        "最终登记复核前只能新增一次逐窗准入取证"
    );
    assert_eq!(requests_before_release, 32);
    assert_eq!(scenario.service_a.requests(), 33);

    // 复核已停住：独立线程占住 DeviceStore 连接锁，再放行复核。锁在请求收尾前
    // 一直由测试线程持有：请求若在锁上排队，就不可能完成；正确实现必须立即以
    // 显式 busy 拒绝，绝不能排队后发布已过复核的旧快照。
    let mut store_hold = DeviceStoreHold::acquire(
        scenario.f.state.store.clone(),
        "A 的 view 发布前 DeviceStore",
    );
    let probe_store = scenario.f.state.store.clone();
    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    let store_probe = std::thread::spawn(move || {
        probe_store.with(|_| {
            let _ = probe_tx.send(());
        });
    });
    assert!(
        probe_rx.recv_timeout(Duration::from_millis(250)).is_err(),
        "DeviceStoreHold 必须真实占住待测路径所用的同一把设备库锁"
    );
    scenario.process_fact_hold.release();
    scenario
        .process_fact_hold
        .assert_not_timed_out("A 的 view 最终登记复核");

    // 在提交必须经过 DeviceStore 的窗口里轮换同一来源的登记凭据；listener 仍只
    // 接受旧凭据，因此“来源已换代”只能由发布侧复核发现，不会被 401 掩盖。
    scenario.write_registration_a(ROTATED_SERVICE_A_PASSWORD, SERVICE_VERSION);

    // 锁仍被测试线程占用：请求必须在有界窗口内以显式 busy 收尾。这里等待的是
    // 终态（响应完成），不是人为 sleep；实现若在连接锁上排队，窗口到期即失败。
    let response_a = response_rx
        .recv_timeout(DEVICE_STORE_BUSY_WAIT)
        .unwrap_or_else(|_| {
            panic!(
                "DeviceStore 连接锁仍被占用时，A 的 view 未在 {}s 内受控收尾（疑似在锁上排队）",
                DEVICE_STORE_BUSY_WAIT.as_secs()
            )
        });
    store_hold.release();
    store_hold.assert_not_timed_out("A 的 view 发布前 DeviceStore");
    store_probe
        .join()
        .expect("DeviceStore 竞争探针线程不得 panic");
    pending_a.await.expect("A view 任务不得 panic");

    let status_a = response_a.status();
    let bytes = response_a
        .into_body()
        .collect()
        .await
        .expect("读取 A view 响应体")
        .to_bytes();
    let body_a = String::from_utf8(bytes.to_vec()).expect("view 响应体必须是 UTF-8");
    assert_eq!(
        status_a, DEVICE_STORE_BUSY_STATUS,
        "DeviceStore 竞争必须以精确 503 受控拒绝（distinct busy，不给 409/403/500），实际 {status_a}: {body_a}"
    );
    let payload_a = parse_json(&body_a);
    assert_eq!(
        payload_a["error"].as_str(),
        Some(DEVICE_STORE_BUSY_CODE),
        "busy 拒绝的 error 必须是 {DEVICE_STORE_BUSY_CODE}：{body_a}"
    );
    assert_eq!(
        payload_a["reasonCode"].as_str(),
        Some(DEVICE_STORE_BUSY_CODE),
        "busy 拒绝的 reasonCode 必须是 {DEVICE_STORE_BUSY_CODE}：{body_a}"
    );
    assert!(
        !body_a.contains(LOCK_WAIT_ROTATE_BODY)
            && !body_a.contains(FAKE_REGISTERED_PASSWORD)
            && !body_a.contains(ROTATED_SERVICE_A_PASSWORD),
        "busy 拒绝回执不得携带旧正文或凭据：{body_a}"
    );
    assert!(
        !body_a.contains("\"messages\"") && !body_a.contains("\"bindingToken\""),
        "busy 拒绝回执不得携带视图正文/绑定令牌：{body_a}"
    );

    // 恢复原登记后再读同一窗口：若旧快照曾被发布，修订已前进（B 的重读会再
    // 推进一次），因此 revision 是比正文更稳的发布证据。
    scenario.write_registration_a(FAKE_REGISTERED_PASSWORD, SERVICE_VERSION);
    let after_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    let after_revision = after_b["revision"].as_u64().expect("B 视图必须带 revision");
    assert_eq!(
        after_revision, published_revision,
        "DeviceStore 竞争窗口内轮换来源后旧快照不得推进共享视图：{published_revision} -> {after_revision}"
    );
    assert!(
        !after_b.to_string().contains(LOCK_WAIT_ROTATE_BODY),
        "旧快照正文不得留在共享视图：{after_b}"
    );
    assert!(
        !after_b.to_string().contains(FAKE_REGISTERED_PASSWORD)
            && !after_b.to_string().contains(ROTATED_SERVICE_A_PASSWORD),
        "共享视图不得记录服务凭据：{after_b}"
    );

    // 另一来源 B 仍可读，并且自己的修订照常推进：A 的竞争拒绝不冻结别的服务。
    scenario
        .service_b
        .append_user_message("msg-lock-rotate-b", "A 竞争拒绝后 B 继续增长");
    let view_b_after =
        view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let b_revision_after = view_b_after["revision"]
        .as_u64()
        .expect("B 视图必须带 revision");
    assert!(
        b_revision_after > b_published,
        "A 的 DeviceStore 竞争不得让 B 停更：{b_published} -> {b_revision_after}"
    );
    assert!(
        view_b_after.to_string().contains("A 竞争拒绝后 B 继续增长"),
        "B 必须继续读到自己的新正文：{view_b_after}"
    );

    assert_eq!(scenario.service_a.writes(), 0, "A 服务不得收到非 GET 请求");
    assert_eq!(scenario.service_b.writes(), 0, "B 服务不得收到非 GET 请求");
}

/// Task 3 review 回归：`/opencode/forms/{id}` 的 detail 读取被真实暂停时撤权。
///
/// 表单结果不经过共享发布，只能靠返回前复核；旧实现会把暂停前读到的官方答案
/// 直接回给已撤设备。断言受控拒绝、不回显旧答案，且另一台设备 B 在 A 撤权
/// 期间仍能读到自己的答案。
#[tokio::test]
async fn windows_form_result_paused_upstream_revoke_returns_no_answer() {
    let scenario = PausableScenario::start(
        "ses-win-revoke-form-mid-a",
        "ses-win-revoke-form-mid-b",
        "c3d4e5f6-c3d4-43e5-83f6-c3d4e5f6a7b8",
        "d4e5f6a7-d4e5-44f6-84a7-d4e5f6a7b8c9",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let token_a = binding_token(&view_a);
    let token_b = binding_token(&view_b);

    // 正对照：撤权前同一路由必须能读到官方答案，排除夹具 404 造成的假绿。
    let (status, body) = call_route(
        &scenario.f.app,
        form_result_request(&scenario.sid_a, "frm-test", &token_a, COOKIE_A),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "撤权前 A 表单结果必须可读：{body}");
    assert!(
        body.contains(FORM_ANSWER_TEXT),
        "撤权前 A 表单结果必须带回官方答案：{body}"
    );

    let hold_a = scenario.service_a.arm_form_detail_hold();
    let _release_on_drop = PausableRelease(Arc::clone(&hold_a));
    let app = scenario.f.app.clone();
    let sid_a = scenario.sid_a.clone();
    let pending_a = tokio::spawn(async move {
        app.oneshot(form_result_request(&sid_a, "frm-test", &token_a, COOKIE_A))
            .await
            .expect("调用 A 表单结果路由")
    });
    tokio::time::timeout(WAIT, hold_a.started.notified())
        .await
        .expect("A 的表单结果读未在 20s 内停到被暂停的 detail 读");

    let revoked = scenario
        .f
        .state
        .store
        .with(|conn| revoke_device(conn, DEVICE_A))
        .expect("吊销内存设备 A");
    assert_eq!(revoked, 1, "A 必须由有效设备更新为 revoked");

    // 另一台设备 B 在 A 撤权期间照常读到自己的官方答案。
    let (status_b, body_b) = call_route(
        &scenario.f.app,
        form_result_request(&scenario.sid_b, "frm-test", &token_b, COOKIE_B),
    )
    .await;
    assert_eq!(
        status_b,
        StatusCode::OK,
        "A 撤权不得影响 B 表单结果：{body_b}"
    );
    assert!(
        body_b.contains(FORM_ANSWER_TEXT),
        "B 必须继续返回自己的官方答案：{body_b}"
    );

    hold_a.release();
    let response_a = tokio::time::timeout(WAIT, pending_a)
        .await
        .expect("被暂停的 A 表单结果必须在放行后收尾")
        .expect("A 表单结果任务不得 panic");
    let status_a = response_a.status();
    let bytes = response_a
        .into_body()
        .collect()
        .await
        .expect("读取 A 表单结果响应体")
        .to_bytes();
    let body_a = String::from_utf8(bytes.to_vec()).expect("表单结果响应体必须是 UTF-8");

    assert_revoked_read_has_no_payload(
        "A 的暂停表单结果",
        status_a,
        &body_a,
        &[
            FORM_ANSWER_TEXT,
            FAKE_REGISTERED_PASSWORD,
            FAKE_EXPLICIT_PASSWORD,
        ],
    );
    assert!(
        !body_a.contains("\"answer\"") && !body_a.contains("\"fields\""),
        "撤权回执不得携带旧答案或题面：{body_a}"
    );
    let detail_path_a = format!("GET /api/session/{}/form/frm-test", scenario.sid_a);
    assert!(
        scenario.service_a.path_count(&detail_path_a) >= 2,
        "正例与撤权例都必须真实读取 detail：{:?}",
        scenario.service_a.paths()
    );
    assert_eq!(scenario.service_a.writes(), 0, "A 服务不得收到非 GET 请求");
    assert_eq!(scenario.service_b.writes(), 0, "B 服务不得收到非 GET 请求");
}

/// Task4 第二个窄片：表单结果交付前的 DeviceStore 竞争。
///
/// 表单结果不经过共享发布，handler 在拿到上游 detail 后还要复核设备是否仍有效。
/// 本用例先把真实 `/api/session/{id}/form/{form_id}` 应答暂停：此时入口设备门已过、
/// 结果尚未交付；再由独立线程占住 DeviceStore 连接锁，然后放行 detail。正确实现
/// 必须以 503 `OC_READ_BUSY` 立即收尾，绝不能在连接锁上排队后把旧答案返回。
///
/// 断言顺序保证「先断言 busy、后释放锁」：只有锁仍被占用时收到的 503 才算通过。
/// 释放后 A/B 两台有效设备各自重读表单结果都必须成功，证明 busy 路径没有吊销
/// 设备或破坏来源登记。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_form_result_delivery_device_store_contention_returns_busy_without_answer() {
    let scenario = PausableScenario::start(
        "ses-win-lock-form-a",
        "ses-win-lock-form-b",
        "d3e4f5a6-d3e4-45f6-87a7-d3e4f5a6b7c8",
        "e4f5a6b7-e4f5-46a7-88b8-e4f5a6b7c8d9",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let token_a = binding_token(&view_a);
    let token_b = binding_token(&view_b);

    // 正例对照：竞争前 A 的同一路由必须能读到官方答案。
    let (status, body) = call_route(
        &scenario.f.app,
        form_result_request(&scenario.sid_a, "frm-test", &token_a, COOKIE_A),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "竞争前 A 表单结果必须可读：{body}");
    assert!(
        body.contains(FORM_ANSWER_TEXT),
        "竞争前 A 表单结果必须带回官方答案：{body}"
    );

    let detail_path_a = format!("GET /api/session/{}/form/frm-test", scenario.sid_a);
    let detail_reads_before = scenario.service_a.path_count(&detail_path_a);

    // 把 A 的真实 detail 应答停住：入口设备门已过，结果尚未交付。
    let detail_hold = scenario.service_a.arm_form_detail_hold();
    let _release_detail_on_drop = PausableRelease(Arc::clone(&detail_hold));
    let app = scenario.f.app.clone();
    let sid_a = scenario.sid_a.clone();
    // 响应用 std 通道回传：有界等待走 OS 时钟，handler 若同步阻塞在连接锁上
    // 也不会拖住“是否按时收尾”的判据。
    let (response_tx, response_rx) = std::sync::mpsc::channel();
    let pending_token_a = token_a.clone();
    let pending_a = tokio::spawn(async move {
        let response = app
            .oneshot(form_result_request(
                &sid_a,
                "frm-test",
                &pending_token_a,
                COOKIE_A,
            ))
            .await
            .expect("调用 A 表单结果路由");
        let _ = response_tx.send(response);
    });
    tokio::time::timeout(WAIT, detail_hold.started.notified())
        .await
        .expect("A 的表单结果读未在有界等待内停到被暂停的 detail 读");
    assert!(
        scenario.service_a.path_count(&detail_path_a) > detail_reads_before,
        "暂停点必须是本次真实 upstream detail 读：{:?}",
        scenario.service_a.paths()
    );

    // 结果已读到、交付复核尚未执行：独立线程占住 DeviceStore 连接锁。
    // 锁在 busy 回执到达前始终不释放；实现若在锁上排队，response_rx 不会在
    // 有界窗口内收到消息。
    let mut store_hold = DeviceStoreHold::acquire(
        scenario.f.state.store.clone(),
        "A 的表单结果交付前 DeviceStore",
    );
    detail_hold.release();

    let response_a = response_rx
        .recv_timeout(DEVICE_STORE_BUSY_WAIT)
        .unwrap_or_else(|_| {
            panic!(
                "DeviceStore 连接锁仍被占用时，A 的表单结果未在 {}s 内受控收尾（疑似在锁上排队后返回答案）",
                DEVICE_STORE_BUSY_WAIT.as_secs()
            )
        });
    // 关键：这里仍在连接锁被占用的窗口内；先断言 busy 回执，再放锁。
    let status_a = response_a.status();
    let bytes = response_a
        .into_body()
        .collect()
        .await
        .expect("读取 A 表单结果响应体")
        .to_bytes();
    let body_a = String::from_utf8(bytes.to_vec()).expect("表单结果响应体必须是 UTF-8");
    assert_eq!(
        status_a, DEVICE_STORE_BUSY_STATUS,
        "DeviceStore 竞争必须以精确 503 受控拒绝（distinct busy，不给 404/409/500），实际 {status_a}: {body_a}"
    );
    let payload_a = parse_json(&body_a);
    assert_eq!(
        payload_a["error"].as_str(),
        Some(DEVICE_STORE_BUSY_CODE),
        "busy 拒绝的 error 必须是 {DEVICE_STORE_BUSY_CODE}：{body_a}"
    );
    assert_eq!(
        payload_a["reasonCode"].as_str(),
        Some(DEVICE_STORE_BUSY_CODE),
        "busy 拒绝的 reasonCode 必须是 {DEVICE_STORE_BUSY_CODE}：{body_a}"
    );
    assert!(
        !body_a.contains(FORM_ANSWER_TEXT)
            && !body_a.contains("\"answer\"")
            && !body_a.contains("\"fields\""),
        "busy 拒绝回执不得携带旧答案或题面：{body_a}"
    );
    assert!(
        !body_a.contains(FAKE_REGISTERED_PASSWORD)
            && !body_a.contains(ROTATED_SERVICE_A_PASSWORD)
            && !body_a.contains(FAKE_EXPLICIT_PASSWORD),
        "busy 拒绝回执不得记录凭据：{body_a}"
    );

    // 锁释放后：A 的重读证明设备与来源仍有效；B 的重读证明别的设备/来源未被
    // 这次 busy 拒绝连带破坏。
    store_hold.release();
    store_hold.assert_not_timed_out("A 的表单结果交付前 DeviceStore");
    pending_a.await.expect("A 表单结果任务不得 panic");

    let (status_a_retry, body_a_retry) = call_route(
        &scenario.f.app,
        form_result_request(&scenario.sid_a, "frm-test", &token_a, COOKIE_A),
    )
    .await;
    assert_eq!(
        status_a_retry,
        StatusCode::OK,
        "busy 拒绝不得吊销 A 或破坏其来源：{body_a_retry}"
    );
    assert!(
        body_a_retry.contains(FORM_ANSWER_TEXT),
        "A 重读必须拿回官方答案：{body_a_retry}"
    );

    let (status_b, body_b) = call_route(
        &scenario.f.app,
        form_result_request(&scenario.sid_b, "frm-test", &token_b, COOKIE_B),
    )
    .await;
    assert_eq!(
        status_b,
        StatusCode::OK,
        "A 的 DeviceStore 竞争不得影响 B 表单结果：{body_b}"
    );
    assert!(
        body_b.contains(FORM_ANSWER_TEXT),
        "B 必须继续返回自己的官方答案：{body_b}"
    );
    assert!(
        !body_b.contains(FAKE_REGISTERED_PASSWORD) && !body_b.contains(FAKE_EXPLICIT_PASSWORD),
        "表单结果回执不得记录凭据：{body_b}"
    );

    assert!(
        scenario.service_a.path_count(&detail_path_a) >= 3,
        "正例、暂停例与重读例都必须真实读取 detail：{:?}",
        scenario.service_a.paths()
    );
    assert_eq!(scenario.service_a.writes(), 0, "A 服务不得收到非 GET 请求");
    assert_eq!(scenario.service_b.writes(), 0, "B 服务不得收到非 GET 请求");
}

/// Task4 SSE 分片：已建立的 Windows 原生 SSE 在 DeviceStore 竞争下的交付边界。
///
/// 竞争不是撤权，也不是来源换代：已建流只能**短暂关闭本流**（不得阻塞到锁释放，
/// 不得把竞争窗口产生的 revision 交给旧流）；不得持久化撤权或破坏来源。锁释放后，
/// 同一设备用原绑定令牌重连必须拿到包含竞争窗口新增正文的最新 revision，并继续
/// 接收后续修订。B 的读与修订作为正对照，证明 busy 没有波及别的设备/来源。
///
/// 确定性时序：A 的事件流已真实建连后，独立线程占住 DeviceStore 连接锁；随后追加
/// 正文并断开 A 的上游事件流，上游按生产 1s 重连并触发补读——这次补读/发布发生在
/// 锁持有期间（共享发布路径不取 DeviceStore）。必须先在锁内确认共享修订槽已发布出
/// 严格大于基线的新修订，再第一次 poll 旧流：旧流的 1s 设备复核 timer 会先于发布
/// 关流，锁释放后再读见证订阅也可能读到锁外完成的补读，二者都会造成假绿。旧 SSE
/// 的帧交付若调用阻塞 `with`，就会卡在锁上；正确实现应显式 busy 后终止本流。锁在
/// 旧流收尾判据完成前不释放。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_established_sse_device_store_contention_closes_stream_then_reconnect_sees_newest_revision(
) {
    let scenario = Scenario::start(
        "ses-win-sse-busy-a",
        "ses-win-sse-busy-b",
        "a7b8c9da-a7b8-49da-89ca-a7b8c9daebfc",
        "b8c9daeb-b8c9-4aeb-8adb-b8c9daebfc0d",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let view_b = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    let _collector = start_collector(&scenario.home);
    let token_a = binding_token(&view_a);
    let baseline_a = view_a["revision"]
        .as_u64()
        .expect("A 基线视图必须带 revision");
    let baseline_b = view_b["revision"]
        .as_u64()
        .expect("B 基线视图必须带 revision");
    // 补读按 info → session → 消息 → pending → inbox 执行；inbox 是最后一条上游读，
    // 命中它即可确定建流补读已走到提交之前。
    let inbox_path_a = format!("GET /api/session/{}/inbox", scenario.sid_a);
    let inbox_reads_before = scenario
        .service_a
        .paths()
        .iter()
        .filter(|path| path.as_str() == inbox_path_a)
        .count();

    // 先建立 A 的 SSE 并确认首帧；事件泵必须已真实连上游，后续断开才是确定的。
    let mut events_a = RevisionStream::open(&scenario.f, &scenario.sid_a, &token_a, COOKIE_A).await;
    let initial_a = await_revision(&mut events_a, "A 首修订").await;
    assert_eq!(initial_a, baseline_a, "A 首帧必须等于已发布视图修订");
    wait_event_upstream(&scenario.service_a, "A", 1).await;

    // 建流会触发一次上游补读；先等这次补读真实发生并排空它可能产生的 revision，
    // 否则竞争窗口里读到的第一帧可能是建流时的旧补读结果，掩盖逐帧 busy 行为。
    let catchup_deadline = Instant::now() + WAIT;
    while scenario
        .service_a
        .paths()
        .iter()
        .filter(|path| path.as_str() == inbox_path_a)
        .count()
        <= inbox_reads_before
    {
        if Instant::now() >= catchup_deadline {
            panic!(
                "A 建流后的上游补读未在 20s 内走到 inbox：{:?}",
                scenario.service_a.paths()
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    loop {
        match tokio::time::timeout(Duration::from_millis(750), events_a.next_revision()).await {
            // 只排空建流补读可能送出的帧；是否已经静默以稍后的共享槽读为准。
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!("A 建流补读把 SSE 提前关闭：{error}"),
            Err(_) => break,
        }
    }

    // 以共享槽内已提交的修订作为竞争基线：上面的 drain 只证明旧流本地读过
    // 哪些帧，不能证明槽已经静默。后面必须等到槽修订严格大于它，才算竞争窗口
    // 的补读真的发布了，而不是锁释放后才补上。
    let baseline_before_contention = scenario
        .f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&scenario.sid_a, &token_a)
        .expect("建流补读后 A 的共享修订槽必须存在且唯一");

    // 占住 DeviceStore：锁在旧流收尾断言完成前一直由测试线程持有。
    let mut store_hold =
        DeviceStoreHold::acquire(scenario.f.state.store.clone(), "A 已建 SSE 的 DeviceStore");
    // 锁内证明：另起线程取同一把连接锁必须在有界窗口内拿不到。
    let probe_store = scenario.f.state.store.clone();
    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    let probe = std::thread::spawn(move || {
        probe_store.with(|_| {
            let _ = probe_tx.send(());
        });
    });
    assert!(
        probe_rx.recv_timeout(Duration::from_millis(250)).is_err(),
        "DeviceStoreHold 必须真实占住待测路径所用的同一把设备库锁"
    );
    scenario
        .service_a
        .append_user_message("msg-sse-busy-window", SSE_BUSY_BODY);
    scenario.service_a.disconnect_event_stream();
    // 生产客户端重连后立即发补读信号；共享发布路径不取设备库，所以这次修订能在
    // 锁持有期间产生——正好把旧 SSE 的逐帧设备复核推到竞争窗口里。
    wait_event_upstream(&scenario.service_a, "A", 2).await;

    // 关键：仍在锁内。先确认共享补读已把竞争窗口的新正文发布成共享修订，再第一次
    // poll 旧流。否则旧流可能只是被 1s 设备复核 timer 关闭；即使新修订其实在锁释放
    // 后才发布，“旧流零 revision 关闭”也会假绿。
    let published_in_lock = wait_shared_revision_above(
        &scenario.f,
        &scenario.sid_a,
        &token_a,
        baseline_before_contention,
        "A 已建 SSE 的竞争窗口",
    )
    .await;

    // 共享修订已在锁内发布：旧流必须短暂关闭且零 revision；若实现阻塞在 DeviceStore
    // 锁上，这里会在有界窗口到期后 RED（而不是靠 sleep 竞速）。
    assert_sse_busy_closed_without_revision(events_a, "A 已建 SSE").await;
    wait_registry_absent(&scenario.f, DEVICE_A, "竞争下 A 的 SSE").await;
    // 先释放锁，再读设备库：旧写法在锁内读 revoked 会等 DeviceStoreHold 的
    // backstop 释放，等于在锁已失效后做断言。
    store_hold.release();
    store_hold.assert_not_timed_out("A 已建 SSE 的 DeviceStore");
    probe.join().expect("DeviceStore 竞争探针线程不得 panic");
    let revoked_a: i64 = scenario.f.state.store.with(|conn| {
        conn.query_row(
            "SELECT revoked FROM remote_devices WHERE id = ?1",
            [DEVICE_A],
            |row| row.get(0),
        )
        .expect("读取 A 撤权状态")
    });
    assert_eq!(revoked_a, 0, "DeviceStore 竞争不得持久化撤权 A");

    // 锁释放后直接查槽（只读、不触发补读）：共享修订必须仍是竞争窗口内发布的
    // 那一版。旧写法在锁释放后才读见证订阅，可能读到锁外才完成的补读，属于假绿。
    let settled_revision = scenario
        .f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&scenario.sid_a, &token_a)
        .expect("锁释放后 A 的共享修订槽必须仍存在且唯一");
    assert_eq!(
        settled_revision, published_in_lock,
        "锁释放本身不得推进共享修订"
    );

    // B 正对照：A 的 busy 窗口不得改写 B 的修订或来源。
    let view_b_after =
        view_until_ready(&scenario.f, &scenario.home, &scenario.sid_b, COOKIE_B).await;
    assert_eq!(
        view_b_after["revision"].as_u64(),
        Some(baseline_b),
        "A 的 DeviceStore 竞争不得推进/重置 B 的修订"
    );

    // 锁释放后按原令牌重连：首帧必须是包含竞争窗口正文的最新共享修订。
    let latest_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    let latest_revision = latest_a["revision"]
        .as_u64()
        .expect("锁释放后的 A 视图必须带 revision");
    let repeated_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    assert_eq!(
        repeated_a["revision"].as_u64(),
        Some(latest_revision),
        "连续 GET 不得重复推进相同视图"
    );
    // 重连触发真实补读，再读相同视图，检查 GET 与 SSE 是否交替推进修订。
    let inbox_before_reopen = scenario
        .service_a
        .paths()
        .iter()
        .filter(|path| *path == &inbox_path_a)
        .count();
    let mut cycle_stream =
        RevisionStream::open(&scenario.f, &scenario.sid_a, &token_a, COOKIE_A).await;
    let _ = await_revision(&mut cycle_stream, "循环检查首修订").await;
    scenario.service_a.disconnect_event_stream();
    wait_event_upstream(&scenario.service_a, "循环检查 A", 3).await;
    let deadline = Instant::now() + WAIT;
    while scenario
        .service_a
        .paths()
        .iter()
        .filter(|path| *path == &inbox_path_a)
        .count()
        <= inbox_before_reopen
    {
        assert!(Instant::now() < deadline, "重连补读未到达 inbox");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let after_catchup =
        view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    assert_eq!(
        after_catchup["revision"].as_u64(),
        Some(latest_revision),
        "相同内容经 SSE 补读和 GET 后不得反复推进修订"
    );
    drop(cycle_stream);
    assert_eq!(
        latest_revision, published_in_lock,
        "主动 GET 不得额外推进修订（共享补读已在锁内发布，GET 只能复用它）"
    );
    assert!(
        latest_a.to_string().contains(SSE_BUSY_BODY),
        "锁释放后的共享视图必须包含竞争窗口新增正文：{latest_a}"
    );

    let mut events_a_again =
        RevisionStream::open(&scenario.f, &scenario.sid_a, &token_a, COOKIE_A).await;
    let reopened = await_revision(&mut events_a_again, "锁释放后 A 重连首修订").await;
    assert_eq!(
        reopened, latest_revision,
        "重连首帧必须是锁释放时的最新共享修订，不得回退到竞争前修订"
    );
    assert!(
        scenario.f.state.sse_registry.has(DEVICE_A),
        "重连后 A 必须重新登记且保持有效"
    );

    // 重连后的流继续工作：再推一版，必须收到更大修订（busy 不是永久的 generation 失效）。
    scenario
        .service_a
        .append_user_message("msg-sse-busy-after", "锁释放后的 A 正文");
    scenario.service_a.disconnect_event_stream();
    wait_event_upstream(&scenario.service_a, "A", 3).await;
    let after_reconnect = await_revision(&mut events_a_again, "锁释放后的 A 续更").await;
    assert!(
        after_reconnect > reopened,
        "busy 后重连的流必须继续收修订：{reopened} -> {after_reconnect}"
    );

    assert_eq!(scenario.service_a.writes(), 0, "A 服务不得收到非 GET 请求");
}

/// Task 1 复审点：**持有逐窗许可之后**的设备库复核必须无等待。
///
/// 复审指出上一轮的 503 用例命中在入口设备门；本轮把竞争放到「许可已在手、
/// 设备复核仍在后面」的位置：view 先通过入口门并在上游 inbox 读处暂停（此刻它
/// 已持有该窗口的读许可），再由另一线程真实占住 DeviceStore，然后放行上游读。
/// 正确实现立即以 503 OC_READ_BUSY 收尾并释放许可；旧写法会在设备库锁上排队，
/// 窗口许可被长期占用，共享修订也可能被污染。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_view_after_window_permit_held_returns_busy_without_waiting_device_store() {
    let scenario = PausableScenario::start(
        "ses-win-permit-busy-a",
        "ses-win-permit-busy-b",
        "f1a2b3c4-f1a2-41b3-81c4-f1a2b3c4d5e6",
        "a2b3c4d5-a2b3-42c4-82d5-a2b3c4d5e6f7",
    )
    .await;

    let view_a = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let published_revision = view_a["revision"].as_u64().expect("A 视图必须带 revision");

    // 让暂停后的读能读到不同正文：若被错误发布，共享修订会前进。
    scenario
        .service_a
        .append_user_message("msg-permit-busy", "许可内设备库竞争正文");
    collect_once_in_for_tests(&scenario.home).await;

    // 请求在真实上游 inbox 读处暂停：此刻入口设备门已过、窗口许可已在手。
    let inbox_hold = scenario.service_a.arm_inbox_hold();
    let _release_inbox = PausableRelease(Arc::clone(&inbox_hold));
    let app = scenario.f.app.clone();
    let sid_a = scenario.sid_a.clone();
    let (response_tx, response_rx) = std::sync::mpsc::channel();
    let pending = tokio::spawn(async move {
        let response = app
            .oneshot(opencode_http::req(
                "GET",
                &format!("/m/api/v1/opencode/view?session_id={sid_a}"),
                Some(COOKIE_A),
                None,
            ))
            .await
            .expect("调用 A 的 Windows 原生 view 路由");
        let _ = response_tx.send(response);
    });
    tokio::time::timeout(WAIT, inbox_hold.started.notified())
        .await
        .expect("A 的 view 未在 20s 内停到被暂停的 inbox 读");
    let inbox_path_a = format!("GET /api/session/{}/inbox", scenario.sid_a);
    assert!(
        scenario.service_a.path_count(&inbox_path_a) >= 1,
        "暂停点必须是真实 upstream inbox 读：{:?}",
        scenario.service_a.paths()
    );

    // 许可确实已被该请求持有：测试线程必须拿不到它。
    let permit = scenario
        .f
        .state
        .opencode_native
        .windows_lock_window_permit_for_tests(&scenario.sid_a, scenario._window_a.pid())
        .expect("A 窗口必须已有读许可");
    assert!(
        tokio::time::timeout(Duration::from_millis(300), permit.lock())
            .await
            .is_err(),
        "暂停中的 view 必须仍持有该窗口的读许可"
    );

    // 真实占住 DeviceStore 连接锁。
    let store_hold = DeviceStoreHold::acquire(
        scenario.f.state.store.clone(),
        "持窗许可后的 DeviceStore 复核",
    );
    let probe_store = scenario.f.state.store.clone();
    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    let probe = std::thread::spawn(move || {
        probe_store.with(|_| {
            let _ = probe_tx.send(());
        });
    });
    assert!(
        probe_rx.recv_timeout(Duration::from_millis(250)).is_err(),
        "DeviceStoreHold 必须真实占住待测路径所用的同一把设备库锁"
    );

    // 放行上游读：接下来就是「持有许可 + 设备库被占」的复核点。
    inbox_hold.release();

    let busy_wait = DEVICE_STORE_BUSY_WAIT;
    let response = response_rx.recv_timeout(busy_wait).unwrap_or_else(|_| {
        panic!(
            "设备库被占住时 A 的 view 未在 {}s 内受控收尾（疑似在锁上排队并占着窗口许可）",
            DEVICE_STORE_BUSY_WAIT.as_secs()
        )
    });
    // 仍在锁内：busy 拒绝不得推进共享修订（只读槽，不触发补读）。
    let token_a = binding_token(&view_a);
    let revision_in_busy = scenario
        .f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&scenario.sid_a, &token_a);
    assert_eq!(
        revision_in_busy,
        Some(published_revision),
        "busy 拒绝期间共享修订不得前进：{published_revision} -> {revision_in_busy:?}"
    );

    let mut store_hold = store_hold;
    store_hold.release();
    store_hold.assert_not_timed_out("持窗许可后的 DeviceStore 复核");
    probe.join().expect("DeviceStore 竞争探针线程不得 panic");
    pending.await.expect("A view 任务不得 panic");

    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读取 A view 响应体")
        .to_bytes();
    let body = String::from_utf8(bytes.to_vec()).expect("view 响应体必须是 UTF-8");
    assert_eq!(
        status, DEVICE_STORE_BUSY_STATUS,
        "持窗许可后的设备库竞争必须精确 503：{status}: {body}"
    );
    assert_eq!(
        parse_json(&body)["error"].as_str(),
        Some(DEVICE_STORE_BUSY_CODE),
        "{body}"
    );
    assert!(
        !body.contains("许可内设备库竞争正文") && !body.contains(FAKE_REGISTERED_PASSWORD),
        "busy 回执不得携带正文或凭据：{body}"
    );

    // 许可已释放：同一窗口的读必须能重新拿到它。
    assert!(
        tokio::time::timeout(Duration::from_secs(2), permit.lock())
            .await
            .is_ok(),
        "busy 收尾后必须释放窗口读许可"
    );

    // 锁释放后不再有该请求的写入路径参与：服务仍零业务写，另一来源照常可读。
    let after = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_B).await;
    assert!(
        after["revision"].as_u64().unwrap_or(0) >= published_revision,
        "共享修订不得回退：{after}"
    );
    assert_eq!(scenario.service_a.writes(), 0);
    assert_eq!(scenario.service_b.writes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_view_permit_device_busy_stops_before_source_discovery() {
    use multi_agents_manager_lib::services::opencode_native::BridgeStartHold;

    let scenario = PausableScenario::start(
        "ses-win-busy-before-discovery-a",
        "ses-win-busy-before-discovery-b",
        "a1b2c3d4-a1b2-43d4-81b2-a1b2c3d4e5f6",
        "b2c3d4e5-b2c3-44e5-82c3-b2c3d4e5f607",
    )
    .await;
    let view = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    let token = binding_token(&view);
    let hub = &scenario.f.state.opencode_native;
    let revision = hub.windows_read_revision_for_tests(&scenario.sid_a, &token);
    assert_eq!(revision, Some(view["revision"].as_u64().unwrap()));
    let pid = scenario._window_a.pid();
    let permit = hub
        .windows_lock_window_permit_for_tests(&scenario.sid_a, pid)
        .expect("已发布窗口必须有读许可");
    let hold = Arc::new(BridgeStartHold::new());
    hub.windows_arm_view_permit_hold_for_tests(&scenario.sid_a, pid, &hold);
    let before = scenario.service_a.paths();
    let app = scenario.f.app.clone();
    let request = opencode_http::req(
        "GET",
        &format!("/m/api/v1/opencode/view?session_id={}", scenario.sid_a),
        Some(COOKIE_A),
        None,
    );
    let pending = tokio::spawn(async move { call_route(&app, request).await });
    tokio::time::timeout(WAIT, hold.started.notified())
        .await
        .expect("view 尚未停在取得窗口许可后、来源读取前");
    assert!(permit.try_lock().is_err(), "许可必须由暂停中的 view 持有");
    assert_eq!(scenario.service_a.paths(), before, "暂停时不得已有上游请求");

    let mut store_hold = DeviceStoreHold::acquire(scenario.f.state.store.clone(), "来源发现前");
    hold.release.notify_one();
    let (status, body) = tokio::time::timeout(DEVICE_STORE_BUSY_WAIT, pending)
        .await
        .expect("设备库仍被占用时 view 必须完成")
        .expect("view 任务不得 panic");
    assert_read_busy(status, &body);
    assert_eq!(
        scenario.service_a.paths(),
        before,
        "取得许可后设备库忙，不能向来源发出任何请求"
    );
    assert_eq!(
        hub.windows_read_revision_for_tests(&scenario.sid_a, &token),
        revision
    );
    assert!(permit.try_lock().is_ok(), "busy 响应必须已释放逐窗许可");
    store_hold.release();
    store_hold.assert_not_timed_out("来源发现前");
}

fn assert_read_busy(status: StatusCode, body: &str) {
    assert_eq!(status, DEVICE_STORE_BUSY_STATUS, "必须受控返回 503：{body}");
    assert_eq!(
        parse_json(body)["error"].as_str(),
        Some(DEVICE_STORE_BUSY_CODE),
        "{body}"
    );
}

async fn read_busy_scenario(label: &str) -> (PausableScenario, String) {
    let scenario = PausableScenario::start(
        &format!("ses-win-{label}-busy-a"),
        &format!("ses-win-{label}-busy-b"),
        "c3d4e5f6-c3d4-45f6-83d4-c3d4e5f60718",
        "d4e5f607-d4e5-4607-84e5-d4e5f6071829",
    )
    .await;
    let view = view_until_ready(&scenario.f, &scenario.home, &scenario.sid_a, COOKIE_A).await;
    (scenario, binding_token(&view))
}

fn request_while_projection_locked(
    f: &Fixture,
    request: axum::http::Request<axum::body::Body>,
) -> axum::response::Response {
    let app = f.app.clone();
    let result = f
        .state
        .opencode_native
        .windows_hold_projection_lock_for_tests(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            tokio::spawn(async move {
                let response = app.oneshot(request).await.expect("调用生产路由");
                let _ = tx.send(response);
            });
            rx.recv_timeout(DEVICE_STORE_BUSY_WAIT)
        });
    result.expect("投影锁仍被占用时路由必须返回，不能在锁上排队")
}

async fn read_busy_response(response: axum::response::Response) -> String {
    let status = response.status();
    assert_eq!(
        status, DEVICE_STORE_BUSY_STATUS,
        "忙握手不得开启流或返回 404/409"
    );
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = std::str::from_utf8(&bytes).unwrap();
    assert_read_busy(status, body);
    body.to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_form_result_projection_busy_returns_busy_without_answer() {
    let (scenario, token) = read_busy_scenario("form-projection").await;
    let request = || form_result_request(&scenario.sid_a, "frm-test", &token, COOKIE_A);
    let (status, body) = call_route(&scenario.f.app, request()).await;
    assert_eq!(status, StatusCode::OK, "无竞争时表单应可读：{body}");
    assert!(body.contains(FORM_ANSWER_TEXT));

    let response = request_while_projection_locked(&scenario.f, request());
    let body = read_busy_response(response).await;
    assert!(
        !body.contains(FORM_ANSWER_TEXT) && !body.contains("\"answer\""),
        "{body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_sse_handshake_projection_busy_rejects_then_reconnects() {
    let (scenario, token) = read_busy_scenario("sse-projection").await;
    let request = opencode_http::req(
        "GET",
        &events_uri(&scenario.sid_a, &token),
        Some(COOKIE_A),
        None,
    );
    let response = request_while_projection_locked(&scenario.f, request);
    read_busy_response(response).await;
    assert!(!scenario.f.state.sse_registry.has(DEVICE_A));

    let mut stream = RevisionStream::open(&scenario.f, &scenario.sid_a, &token, COOKIE_A).await;
    let revision = tokio::time::timeout(WAIT, stream.next_revision())
        .await
        .expect("解除投影锁后重连必须收到修订首帧")
        .expect("重连不得在修订首帧前断开");
    assert_eq!(
        scenario
            .f
            .state
            .opencode_native
            .windows_read_revision_for_tests(&scenario.sid_a, &token),
        Some(revision)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_sse_handshake_post_context_device_busy_rejects_without_waiting() {
    let (scenario, token) = read_busy_scenario("sse-post-context").await;
    let f = &scenario.f;
    f.handshake_hold.arm();
    let _release_handshake = HoldRelease(&f.handshake_hold);
    let app = f.app.clone();
    let request = opencode_http::req(
        "GET",
        &events_uri(&scenario.sid_a, &token),
        Some(COOKIE_A),
        None,
    );
    let pending = tokio::spawn(async move { app.oneshot(request).await.unwrap() });
    f.handshake_hold.wait_entered(Instant::now() + WAIT).await;
    assert!(f.state.sse_registry.has(DEVICE_A));
    let mut store_hold = DeviceStoreHold::acquire(f.state.store.clone(), "SSE 解析会话后");
    f.handshake_hold.release();
    let response = tokio::time::timeout(DEVICE_STORE_BUSY_WAIT, pending)
        .await
        .expect("解析会话后设备库忙，SSE 握手不得等待锁")
        .unwrap();
    read_busy_response(response).await;
    assert!(!f.state.sse_registry.has(DEVICE_A));
    store_hold.release();
    store_hold.assert_not_timed_out("SSE 解析会话后");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_sse_handshake_initial_device_busy_rejects_without_waiting() {
    use axum::extract::{Query, State};
    use multi_agents_manager_lib::remote::opencode_native::native_events;

    let (scenario, token) = read_busy_scenario("sse-initial").await;
    let f = &scenario.f;
    let mut store_hold = DeviceStoreHold::acquire(f.state.store.clone(), "SSE 握手入口");
    let state = Arc::clone(&f.state);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        header::COOKIE,
        axum::http::HeaderValue::from_static(COOKIE_A),
    );
    let query = Query(std::collections::HashMap::from([
        ("session_id".into(), scenario.sid_a.clone()),
        ("expected_binding_token".into(), token),
    ]));
    // 单测握手入口复核，外层共用配对中间件不在本任务范围内。
    let pending = tokio::spawn(native_events(State(state), headers, query));
    let response = tokio::time::timeout(DEVICE_STORE_BUSY_WAIT, pending)
        .await
        .expect("握手入口必须在设备库锁释放前返回")
        .unwrap();
    read_busy_response(response).await;
    assert!(!f.state.sse_registry.has(DEVICE_A));
    store_hold.release();
    store_hold.assert_not_timed_out("SSE 握手入口");
}
