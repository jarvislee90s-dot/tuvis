#![cfg(all(target_os = "windows", feature = "opencode-coordinator-tests"))]
//! OpenCode Windows 共享新建生命周期（`POST /m/api/v1/session-create`）的产品入口
//! 集成测试（Task 2 契约）。
//!
//! 运行（必须带 feature，否则本文件被 cfg 筛空）：
//! `cargo test --manifest-path src-tauri/Cargo.toml --features opencode-coordinator-tests
//!  --test opencode_native_windows_window_only_create windows_session_create_`
//!
//! 目标语义（替代旧「空白窗口 only」）：
//! 1. 受控直起：起窗经 `CreateTaskHub::launcher(&CreateLaunchRequest)` 交付**请求期
//!    冻结的绝对入口**与固定空 argv（Windows OpenCode 裸命令）；不得再回落
//!    `resume_spawner` 的旧终端启动器，也不得按裸名二次搜索。
//! 2. 可信定位：只认 `CreateTaskHub::locator(&LaunchedRoot, &LaunchScope)` 的
//!    `Found`——`Pending` 有界继续等，`Ambiguous`/`RootGone` 直接失败且**零文本零
//!    按键**。文本只发往 Found 的本次根进程，同目录既有旧 TUI 天然不在候选面。
//! 3. 严格派发与严格读屏：tracked 路径经 `inject_strict_text`/`inject_strict_key`
//!    发往**同一 contrived PID**，屏读一律经 `strict_screen(pid)`（`Err` = 读失败，
//!    按未识别轮收口）；通用 `injector` / `screen_probe` 与旧 `resume_spawner` 必须
//!    零调用。
//! 4. 会话归属：`opened_probe(本次 pid, 精确代际, sid)` 必须返回 `Some(true)`，且
//!    `readback(tool, root, sid, cutoff)` 必须给出「会话创建 ≥ 本次起窗锚」与
//!    「派发边界之后确有本次首句」的证据，才认 SID。同目录旧会话即使戳匹配（相同
//!    `hi`）也不得认成功；观察 `None`/`Some(false)`、旧创建时刻、缺派发后正文或
//!    正文对不上，一律不得落 done。tracked 路径**不再调用**普通 `confirm_probe`。
//! 5. 首句：空白 → 服务端按默认 `hi` 发送；显式 → 原样透传；两者都恰一次。
//! 6. 重复同 requestId（同进程命中同一任务 / 同库新 Hub 被持久占位拒绝）不二次
//!    起窗、不二次发送；同 ID 异目录/异正文必须冲突收口。
//! 7. 运行前置观察器：`observer_ready` 在严格派发前必须为真；恒 false 时保留已起
//!    窗口、所有严格写（文本/按键/屏读）为零，任务如实失败且不可重试起窗。
//! 8. `retryableBeforeLaunch`：仅 launcher `Err` 以 `LAUNCH_SPAWN_FAIL: ` 开头为
//!    true；`LAUNCH_ROOT_UNVERIFIED` 等「可能已起进程」一律 false。
//! 9. v2 回读首条缺陷不回落：真实 SQLite 夹具中首条派发后 user 消息缺正文/坏
//!    JSON 时必须返回未知，不得拿第二条正确正文冒充首句。
//! 10. D21 目录边界：合成临时树内「合法缺多段」目标必须建齐并以其 canonical
//!    真值起窗/定位；文本层黑名单（`.ssh`）、非 ASCII、父路径为普通文件的
//!    mkdir 失败、junction 真身命中黑名单（`AppData`）四类负例一律零目录创建、
//!    零起窗、零严格写、零任务/意向占位。负例只操作 `CARGO_MANIFEST_DIR/target`
//!    下独立临时树与合成 junction，不读取真实用户目录、不写利用代码。
//!
//! 夹具边界：`DeviceStore::memory()`（进程内镜像库）+ `CreateTaskHub::stub_with`
//! 覆写 `program_resolver` / `launcher` / `locator` / `confirm_target` /
//! `inject_strict_text` / `inject_strict_key` / `observer_ready` / `opened_probe` /
//! `strict_screen` / `readback` / `discoverer`；`launcher` 只记录请求并返回固定根锚
//! （零真实起窗；`launch_error` 变体只返回结构化 Err），定位/屏读/观察/回读按脚本化
//! 假体作答，端点夹具的 `readback` 绝不开真实 DB。v2 回读用例单列：直接调用公开
//! `inject::create_discover::readback_new_session` 读 tempdir 内真实 SQLite 副本
//! （不接触 `~/.tuvis`）。不启动真实窗口、不启动 Tuvis GUI。落盘目录仅用于
//! mkdir/canonicalize 校验链，测试结束即删。
//!
//! 红线：不 `#[ignore]`、不改弱既有其他 CLI 断言；红灯即缺口指纹。

use std::collections::VecDeque;
use std::path::{Path as StdPath, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt as _;
use rusqlite::Connection;
use serde_json::{json, Value};
use tower::ServiceExt as _;

use multi_agents_manager_lib::inject::create_discover::{readback_new_session, NewSessionEvidence};
use multi_agents_manager_lib::inject::engine::Injector;
use multi_agents_manager_lib::inject::families::FamilySpec;
use multi_agents_manager_lib::inject::resume::{SpawnFn, SpawnSpec};
use multi_agents_manager_lib::linker::program_locator::{
    LocatorError, ProgramSource, ResolvedProgram,
};
use multi_agents_manager_lib::remote::content::SessionMessage;
use multi_agents_manager_lib::remote::pairing::{persist_device, DeviceStore, NewDevice};
use multi_agents_manager_lib::remote::server::{
    router, CreateDiscoverFn, CreateLaunchRequest, CreateManagedPin, CreateTaskHub,
    CreateTaskShared, LaunchedRoot, RemoteState, SseRegistry,
};
use multi_agents_manager_lib::services::opencode_native::policy::{
    write_policy, OpenCodeInteractionPolicy,
};
use multi_agents_manager_lib::services::opencode_native::types::{
    PublicNativeView, ServiceDescriptor,
};
use multi_agents_manager_lib::services::opencode_native::{DiscoveryInput, NativeHub, RuntimeKey};
use multi_agents_manager_lib::session::SessionsResponse;
use multi_agents_manager_lib::window::launch_track::{LaunchScope, LocateOutcome, TuiTarget};

const DEVICE_ID: &str = "dev-window-only-create";
const OTHER_DEVICE_ID: &str = "dev-window-only-other";
const SESSION_ID: &str = "ses-shared-create-1";
/// 同目录既有旧会话：同 `hi`、同戳，但绝不可能是本次新建的会话。
const OLD_SESSION_ID: &str = "ses-old-shared-create-0";
/// 本次请求由 launcher 亲手拉起的根进程（固定锚；launcher 只记录、绝不起进程）。
const LAUNCHED_ROOT_PID: u32 = 5150;
const LAUNCHED_ROOT_CREATED_MS: u64 = 1_700_000_123_456;
const LAUNCHED_ROOT_FILETIME: u64 = 116_444_736_000_000_000 + LAUNCHED_ROOT_CREATED_MS * 10_000;
/// 同目录既有旧 TUI：任何路径都不允许把首句发到它。
const OLD_TUI_PID: u32 = 4242;

/// 请求期冻结的绝对入口（program_resolver 假体产物；launcher 假体零 stat）。
fn frozen_launch_entry() -> PathBuf {
    PathBuf::from(r"C:\mock\opencode\bin\opencode.exe")
}

/// opencode idle 锚（`anchor_ledger.rs` CREATE_IDLE）：连续两读命中才注入首句。
fn opencode_idle_screen() -> Vec<String> {
    vec!["ask anything".to_string()]
}

/// 严格文本缝的一次成功派发记录：目标 pid / 已核验代际 / 实际注入文本 /
/// 缝返回的「提交 Enter」时刻（epoch ms，回读边界的权威来源）。
struct StrictTextRecord {
    pid: u32,
    created_ms: u64,
    text: String,
    committed_ms: i64,
}

/// 严格文本缝假体返回的提交时刻：固定正 epoch ms（与起窗锚同日、恒大于 0）。
const STRICT_TEXT_COMMITTED_MS: i64 = LAUNCHED_ROOT_CREATED_MS as i64 + 2_000;

/// 记录型通用注入器：共享新建的 tracked 路径**不得**经它派发（必须走严格缝）。
#[derive(Default)]
struct RecordingInjector {
    texts: StdMutex<Vec<(u32, String)>>,
    keys: StdMutex<Vec<(u32, String)>>,
}

impl RecordingInjector {
    fn text_count(&self) -> usize {
        self.texts.lock().unwrap().len()
    }

    fn key_count(&self) -> usize {
        self.keys.lock().unwrap().len()
    }
}

impl Injector for RecordingInjector {
    fn name(&self) -> &'static str {
        "shared-create-generic-recorder"
    }

    fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
        self.texts.lock().unwrap().push((pid, text.to_string()));
        Ok(())
    }

    fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
        self.keys.lock().unwrap().push((pid, key.to_string()));
        Ok(())
    }
}

/// 记录型旧终端启动器：共享新建改走 `launcher` 后这里必须恒为零次（不得同时再开
/// 一个 Windows Terminal 窗口）。
#[derive(Default)]
struct RecordingSpawner {
    specs: StdMutex<Vec<SpawnSpec>>,
}

impl RecordingSpawner {
    fn calls(&self) -> usize {
        self.specs.lock().unwrap().len()
    }
}

/// 测试自建目录：Drop 时递归删除（只删本测试的 target 子目录）。
struct TempProject {
    path: PathBuf,
}

impl TempProject {
    fn new(tag: &str) -> Self {
        let unique = format!(
            "{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        // %TEMP% 位于 AppData，会被 create 域凭据黑名单正确拒绝；改用 CARGO_MANIFEST_DIR
        // 下的 target 子目录（ASCII、非黑名单段），与既有 C6 端点用例同一策略。
        let path = StdPath::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(unique);
        std::fs::create_dir_all(&path).expect("建测试项目目录");
        Self { path }
    }

    fn display(&self) -> String {
        self.path.display().to_string()
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 严格屏读假体：按调用序弹屏；耗尽/读失败一律 Err（内核按未识别轮收口）。
/// tracked 路径的唯一读屏来源——`Err` 明确表达「读不到」，绝不回退祖先控制台。
struct ScreenScript {
    screens: StdMutex<VecDeque<Vec<String>>>,
}

impl ScreenScript {
    fn new(screens: Vec<Vec<String>>) -> Arc<Self> {
        Arc::new(Self {
            screens: StdMutex::new(screens.into()),
        })
    }

    fn idle_twice() -> Arc<Self> {
        Self::new(vec![opencode_idle_screen(), opencode_idle_screen()])
    }

    fn next(&self) -> Result<Vec<String>, String> {
        self.screens
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| "fixture: 严格屏读无更多帧".to_string())
    }
}

/// locator 脚本：按调用序作答，耗尽后重复 `fallback`（Pending 用尽预算 / Found
/// 稳定命中都用它表达）。
struct LocateScript {
    outcomes: StdMutex<VecDeque<LocateOutcome>>,
    fallback: LocateOutcome,
}

impl LocateScript {
    fn new(outcomes: Vec<LocateOutcome>, fallback: LocateOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcomes: StdMutex::new(outcomes.into()),
            fallback,
        })
    }

    fn found(pid: u32) -> Arc<Self> {
        let found = LocateOutcome::Found(TuiTarget {
            pid,
            created: LAUNCHED_ROOT_CREATED_MS,
            creation_filetime: Some(LAUNCHED_ROOT_FILETIME),
        });
        Self::new(vec![found], found)
    }

    fn pending_then_found(pid: u32) -> Arc<Self> {
        let found = LocateOutcome::Found(TuiTarget {
            pid,
            created: LAUNCHED_ROOT_CREATED_MS,
            creation_filetime: Some(LAUNCHED_ROOT_FILETIME),
        });
        Self::new(vec![LocateOutcome::Pending, found], found)
    }

    fn always(outcome: LocateOutcome) -> Arc<Self> {
        Self::new(Vec::new(), outcome)
    }

    fn next(&self) -> LocateOutcome {
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(self.fallback)
    }
}

/// 与工具上下文无关的假体契约（每次构建新装配）。
struct FixtureOptions {
    screens: Arc<ScreenScript>,
    locate: Arc<LocateScript>,
    discoverer: Box<CreateDiscoverFn>,
    /// 本次窗口原生 `Opened` 观察：`Some(true)` = 该 pid/代际确实打开了该 SID。
    opened: Arc<dyn Fn(u32, u64, &str) -> Option<bool> + Send + Sync>,
    /// 本次新会话回读证据：`(sid, cutoff_ms, 实际已发送首句)` → 会话创建时刻 +
    /// 派发后最早 user 正文。`Ok(None)` = 无证据；`Err` = 库不可读（一律不得认成功）。
    /// 第三参由夹具从 strict_text 记录里取末条，避免硬编码模板/签名。
    readback: Arc<
        dyn Fn(&str, i64, Option<&str>) -> Result<Option<NewSessionEvidence>, String> + Send + Sync,
    >,
    /// 发包前根/目标代际复核（仅记录/脚本化；scope 由 locator 记录断言）。
    track_confirm: Arc<dyn Fn(&LaunchedRoot, &TuiTarget) -> bool + Send + Sync>,
    /// 运行前置：本次新窗观察器就绪（生产 = `windows_creation_observer_ready`，
    /// stub 默认 true）。恒 false 时必须「已起窗但在任何严格写之前」失败。
    observer_ready: Arc<dyn Fn(u32, u64) -> bool + Send + Sync>,
    /// launcher 错误注入：`Some(msg)` = 起窗直接 Err（零真实进程），用于
    /// `retryableBeforeLaunch` 契约；`None` = 固定根锚成功（常规夹具）。
    launch_error: Option<String>,
}

/// 常规成功路径：物化发现返回本次新建会话；观察确认为该 SID，回读证据同时满足
/// 「创建不早于起窗锚」与「派发后有本次首句」，代际复核通过。
fn found_session(screens: Arc<ScreenScript>, locate: Arc<LocateScript>) -> FixtureOptions {
    FixtureOptions {
        screens,
        locate,
        discoverer: Box::new(|_, _, _| vec![SESSION_ID.to_string()]),
        opened: Arc::new(|_pid, _created, sid| (sid == SESSION_ID).then_some(true)),
        readback: Arc::new(|sid, _cutoff, sent_text| {
            Ok((sid == SESSION_ID).then(|| NewSessionEvidence {
                session_created_ms: Some(LAUNCHED_ROOT_CREATED_MS as i64 + 1_000),
                first_user_text_after: sent_text.map(str::to_string),
            }))
        }),
        track_confirm: Arc::new(|_, _| true),
        // 与生产 stub 一致：观察器默认就绪，常规成功路径据此进入严格派发。
        observer_ready: Arc::new(|_, _| true),
        launch_error: None,
    }
}

struct Fixture {
    state: Arc<RemoteState>,
    app: Router,
    store: DeviceStore,
    spawner: Arc<RecordingSpawner>,
    injector: Arc<RecordingInjector>,
    strict_texts: Arc<StdMutex<Vec<StrictTextRecord>>>,
    strict_keys: Arc<StdMutex<Vec<(u32, u64, String)>>>,
    strict_screen_calls: Arc<StdMutex<Vec<(u32, u64)>>>,
    screen_probe_calls: Arc<AtomicUsize>,
    launch_requests: Arc<StdMutex<Vec<CreateLaunchRequest>>>,
    locate_roots: Arc<StdMutex<Vec<LaunchedRoot>>>,
    locate_scopes: Arc<StdMutex<Vec<(PathBuf, String)>>>,
    locate_calls: Arc<AtomicUsize>,
    track_confirm_calls: Arc<AtomicUsize>,
    opened_calls: Arc<StdMutex<Vec<(u32, u64, String)>>>,
    observer_calls: Arc<StdMutex<Vec<(u32, u64)>>>,
    readback_calls: Arc<StdMutex<Vec<(String, i64)>>>,
    confirm_calls: Arc<AtomicUsize>,
    projection_calls: Arc<StdMutex<Vec<(String, u32, u64)>>>,
    dialog_calls: Arc<AtomicUsize>,
}

impl Fixture {
    fn launch_requests(&self) -> Vec<CreateLaunchRequest> {
        self.launch_requests.lock().unwrap().clone()
    }

    fn locate_scopes(&self) -> Vec<(PathBuf, String)> {
        self.locate_scopes.lock().unwrap().clone()
    }

    /// 严格文本缝的成功派发记录（含提交 Enter 时刻）。
    fn strict_texts(&self) -> Vec<StrictTextRecord> {
        self.strict_texts
            .lock()
            .unwrap()
            .iter()
            .map(|record| StrictTextRecord {
                pid: record.pid,
                created_ms: record.created_ms,
                text: record.text.clone(),
                committed_ms: record.committed_ms,
            })
            .collect()
    }

    /// 严格屏读收到的 `(pid, created_ms)`：两者都必须等于本次目标。
    fn strict_screen_reads(&self) -> Vec<(u32, u64)> {
        self.strict_screen_calls.lock().unwrap().clone()
    }

    /// 回读记录的 `(sid, cutoff_ms)`：cutoff 必须是正数派发边界。
    fn readback_calls(&self) -> Vec<(String, i64)> {
        self.readback_calls.lock().unwrap().clone()
    }

    fn opened_sids(&self) -> Vec<String> {
        self.opened_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, _, sid)| sid.clone())
            .collect()
    }

    /// 观察器就绪探针收到的 `(pid, 创建代际)`：必须恒为本次目标。
    fn observer_reads(&self) -> Vec<(u32, u64)> {
        self.observer_calls.lock().unwrap().clone()
    }
}

fn seed_device(store: &DeviceStore, id: &str, name: &str) {
    store.with(|conn| {
        persist_device(
            conn,
            &NewDevice {
                id: id.to_string(),
                name: name.to_string(),
                ua: format!("ua-{id}"),
                origin_ip: format!("127.0.0.1#{id}"),
                via: "lan".to_string(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .expect("写入配对设备");
    });
}

/// native_only 策略 + 原生远控开关关闭：Windows 新建仍走共享创建入口（不是旧交互
/// 原生链），策略面不影响共享生命周期。
fn seed_policy_off(store: &DeviceStore) {
    write_policy(store, OpenCodeInteractionPolicy::NativeOnly).expect("写入 native_only 策略");
    store.with(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('remote.opencode_enabled', 'false')",
            [],
        )
        .expect("关闭原生远控开关");
    });
}

fn build_fixture(store: DeviceStore, discovery_home: PathBuf, options: FixtureOptions) -> Fixture {
    build_fixture_configured(store, discovery_home, options, |_| {})
}

/// 仅改本测试自己的协调器注入缝；不接入真实用户环境。
fn build_fixture_configured(
    store: DeviceStore,
    discovery_home: PathBuf,
    options: FixtureOptions,
    configure: impl FnOnce(&mut CreateTaskHub),
) -> Fixture {
    let injector = Arc::new(RecordingInjector::default());
    let spawner = Arc::new(RecordingSpawner::default());
    let strict_texts = Arc::new(StdMutex::new(Vec::new()));
    let strict_keys = Arc::new(StdMutex::new(Vec::new()));
    let strict_screen_calls = Arc::new(StdMutex::new(Vec::new()));
    let screen_probe_calls = Arc::new(AtomicUsize::new(0));
    let launch_requests = Arc::new(StdMutex::new(Vec::new()));
    let locate_roots = Arc::new(StdMutex::new(Vec::new()));
    let locate_scopes = Arc::new(StdMutex::new(Vec::new()));
    let locate_calls = Arc::new(AtomicUsize::new(0));
    let track_confirm_calls = Arc::new(AtomicUsize::new(0));
    let opened_calls = Arc::new(StdMutex::new(Vec::new()));
    let observer_calls = Arc::new(StdMutex::new(Vec::new()));
    let readback_calls = Arc::new(StdMutex::new(Vec::new()));
    let confirm_calls = Arc::new(AtomicUsize::new(0));
    let projection_calls = Arc::new(StdMutex::new(Vec::new()));
    let dialog_calls = Arc::new(AtomicUsize::new(0));

    let mut hub = CreateTaskHub::stub_with(options.discoverer);
    // 服务与窗口事实仅是编排假体，不证明生产发现或视图链路。
    hub.prepare_managed = Box::new(|_, _| Ok(managed_service_fixture()));
    hub.verify_managed_window = Box::new(|_, _, _, _| Ok(()));
    hub.verify_managed_generation = Box::new(|_, _, _| Ok(()));

    // 程序定位：冻结绝对入口（生产唯一选择结果的测试替身）。
    hub.program_resolver = Box::new(|tool: &str| -> Result<ResolvedProgram, LocatorError> {
        let entry = frozen_launch_entry();
        Ok(ResolvedProgram {
            tool_id: tool.to_string(),
            launch_entry: entry.clone(),
            binary: entry,
            source: ProgramSource::Path,
            wrapper: false,
        })
    });

    // 受控直起：只记录请求，返回固定根锚（零真实进程）；`launch_error` 夹具则
    // 直接结构化失败（仍记录请求——端点必须受理后才进入起窗段）。
    {
        let requests = launch_requests.clone();
        let launch_error = options.launch_error.clone();
        hub.launcher = Box::new(move |request: &CreateLaunchRequest| {
            requests.lock().unwrap().push(request.clone());
            match &launch_error {
                Some(error) => Err(error.clone()),
                None => Ok(LaunchedRoot {
                    pid: LAUNCHED_ROOT_PID,
                    created_ms: LAUNCHED_ROOT_CREATED_MS,
                    root_creation_filetime: Some(LAUNCHED_ROOT_FILETIME),
                }),
            }
        });
    }

    // 运行前置：观察器就绪（脚本化；恒 false = 起窗后、严格写之前的失败臂）。
    {
        let script = options.observer_ready.clone();
        let calls = observer_calls.clone();
        hub.observer_ready = Box::new(move |pid: u32, created_ms: u64| {
            calls.lock().unwrap().push((pid, created_ms));
            script(pid, created_ms)
        });
    }

    // 可信定位：脚本化作答，记录根锚与作用域（期望程序 / 目标目录）。
    {
        let script = options.locate.clone();
        let roots = locate_roots.clone();
        let scopes = locate_scopes.clone();
        let calls = locate_calls.clone();
        hub.locator = Box::new(move |root: &LaunchedRoot, scope: &LaunchScope<'_>| {
            calls.fetch_add(1, Ordering::SeqCst);
            roots.lock().unwrap().push(*root);
            scopes
                .lock()
                .unwrap()
                .push((scope.expected_program.to_path_buf(), scope.cwd.to_string()));
            script.next()
        });
    }

    // 发包前代际复核：记录调用；目标/pregeneration 由脚本假体判定。
    {
        let script = options.track_confirm.clone();
        let calls = track_confirm_calls.clone();
        hub.confirm_target = Box::new(
            move |root: &LaunchedRoot, target: &TuiTarget, _scope: &LaunchScope<'_>| {
                calls.fetch_add(1, Ordering::SeqCst);
                script(root, target)
            },
        );
    }

    // 严格 PID 文本/按键派发：tracked 路径唯一出手面。文本缝返回「已提交 Enter」
    // 的真实时刻（i64）——新窗回读边界取它，必须为正 epoch ms。
    {
        let texts = strict_texts.clone();
        hub.inject_strict_text = Box::new(
            move |pid: u32,
                  created_ms: u64,
                  text: &str,
                  _spec: &FamilySpec,
                  before_enter: &dyn Fn() -> Result<(), String>| {
                before_enter()?;
                texts.lock().unwrap().push(StrictTextRecord {
                    pid,
                    created_ms,
                    text: text.to_string(),
                    committed_ms: STRICT_TEXT_COMMITTED_MS,
                });
                // 返回「真正提交 Enter」的时刻：新窗回读边界的权威来源，必须为正。
                Ok(STRICT_TEXT_COMMITTED_MS)
            },
        );
    }
    {
        let keys = strict_keys.clone();
        hub.inject_strict_key = Box::new(
            move |pid: u32, created_ms: u64, key: &str, _spec: &FamilySpec| {
                keys.lock()
                    .unwrap()
                    .push((pid, created_ms, key.to_string()));
                Ok(())
            },
        );
    }

    // 本次窗口原生 Opened 观察：记录 (pid, 代际, sid) 后交脚本判定。
    {
        let script = options.opened.clone();
        let calls = opened_calls.clone();
        hub.opened_probe = Box::new(move |pid: u32, created_ms: u64, sid: &str| {
            calls
                .lock()
                .unwrap()
                .push((pid, created_ms, sid.to_string()));
            script(pid, created_ms, sid)
        });
    }

    // 图2：持久 confirmed 前按投影实际使用的身份复核——测试假体只认夹具身份串。
    hub.window_identity_verify = Box::new(|_, _, _, expected| expected == "test-window-identity");

    // 本次新会话回读证据（P1）：记录 (sid, cutoff)，第三参取夹具已记录的实际发送文本。
    // `Err`/`Ok(None)`/旧创建时刻/派发后无正文 都由 options.readback 脚本决定，
    // 但**任何情况都不打开真实 DB**。
    {
        let script = options.readback.clone();
        let calls = readback_calls.clone();
        let texts = strict_texts.clone();
        hub.readback = Box::new(
            move |tool: &str,
                  root: &StdPath,
                  sid: &str,
                  cutoff_ms: i64|
                  -> Result<Option<NewSessionEvidence>, String> {
                calls.lock().unwrap().push((sid.to_string(), cutoff_ms));
                let _ = (tool, root);
                let sent_text = texts
                    .lock()
                    .unwrap()
                    .last()
                    .map(|record| record.text.clone());
                script(sid, cutoff_ms, sent_text.as_deref())
            },
        );
    }

    // 严格 PID 屏读：tracked 路径的唯一读屏来源（记录 (pid, created_ms)；脚本帧或 Err）。
    {
        let script = options.screens.clone();
        let calls = strict_screen_calls.clone();
        hub.strict_screen = Box::new(
            move |pid: u32, created_ms: u64| -> Result<Vec<String>, String> {
                calls.lock().unwrap().push((pid, created_ms));
                script.next()
            },
        );
    }

    // 旧终端启动器记录器：共享新建应完全不经过它。
    let spawner_fn: Arc<SpawnFn> = {
        let recorder = spawner.clone();
        Arc::new(move |spec: &SpawnSpec| {
            recorder.specs.lock().unwrap().push(spec.clone());
            Ok(())
        })
    };

    {
        let texts = strict_texts.clone();
        let calls = projection_calls.clone();
        hub.project_created_window = Box::new(move |_, sid, target, device_id| {
            assert_eq!(device_id, DEVICE_ID, "投影必须使用发起创建的设备身份");
            calls.lock().unwrap().push((
                sid.to_string(),
                target.pid,
                target.creation_filetime.expect("测试窗口必须有 FILETIME"),
            ));
            assert_eq!(target.pid, LAUNCHED_ROOT_PID);
            assert_eq!(target.created, LAUNCHED_ROOT_CREATED_MS);
            assert_eq!(target.creation_filetime, Some(LAUNCHED_ROOT_FILETIME));
            let text = texts
                .lock()
                .unwrap()
                .last()
                .map(|r| r.text.clone())
                .ok_or_else(|| "fixture: no committed first message".to_string())?;
            Ok((
                projected_first_message_fixture(sid, &text),
                "test-window-identity".to_string(),
            ))
        });
    }
    configure(&mut hub);

    let native = NativeHub::with_isolated_sources_for_tests(
        store.clone(),
        DiscoveryInput {
            state_file: discovery_home
                .join(".local")
                .join("state")
                .join("opencode")
                .join("service.json"),
            home: discovery_home,
        },
        Arc::new(|_pid: u32| None),
        None,
        None,
    );

    let screen_probe_calls_for_state = screen_probe_calls.clone();
    let confirm_calls_for_probe = confirm_calls.clone();
    let dialog_calls_for_probe = dialog_calls.clone();
    let empty = || SessionsResponse {
        sessions: Vec::new(),
        total_count: 0,
        waiting_count: 0,
    };
    let state = Arc::new(RemoteState {
        confirm_source: Box::new(|_, _, _| Err("测试未配置严格确认源".into())),

        session_source: Box::new(empty),
        board_snapshot_source: Some(Box::new(|| {
            multi_agents_manager_lib::adapter::scan_bus::RemoteSessionSnapshot {
                data: SessionsResponse {
                    sessions: Vec::new(),
                    total_count: 0,
                    waiting_count: 0,
                },
                window_creations: Default::default(),
                version: 1,
            }
        })),
        fresh_session_snapshot: {
            Box::new(
                move |_| multi_agents_manager_lib::adapter::scan_bus::FreshSnapshot {
                    data: empty(),
                    window_creations: Default::default(),
                    version: 1,
                    epoch: 1,
                    degraded: false,
                    scanned_at: std::time::Instant::now(),
                    relay_observations: Vec::new(),
                },
            )
        },
        // 函数体（不是已求值的 Vec）：这些字段是注入缝，不能被调用一次就固化成空表。
        pairing_counter: Box::new(Vec::new),
        board_hidden_ids: Box::new(Vec::new),
        board_hidden_hide: Arc::new(|_| 0usize),
        board_hidden_unhide: Arc::new(|_| 0usize),
        unread_mark_read: Arc::new(|_, _, _| ()),
        session_close: Arc::new(|_| Ok(())),
        store: store.clone(),
        host_source: Box::new(|| {
            json!({
                "host": { "name": "window-only-fixture", "platform": "windows", "version": "0.0.0-test" },
                "enabledTools": ["opencode"]
            })
        }),
        message_source: Box::new(|_, _, _| Err("fixture: 未注入会话内容源".to_string())),
        path_source: Box::new(|_, _, _| (Vec::new(), false)),
        watcher_tx: tokio::sync::broadcast::channel(16).0,
        sse_registry: Arc::new(SseRegistry::default()),
        max_devices_source: Box::new(|| 3),
        pin_limiter: StdMutex::new(multi_agents_manager_lib::remote::pin::PinRateLimiter::new()),
        global_pin_limiter: StdMutex::new(
            multi_agents_manager_lib::remote::pin::PinRateLimiter::global(),
        ),
        pin_source: Box::new(|| Some("1234".to_string())),
        now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
        via_hosts_source: Box::new(|| None),
        rate_bucket_channels_source: Box::new(Vec::new),
        injector: injector.clone(),
        resume_spawner: spawner_fn,
        archive_source: Box::new(Vec::new),
        archive_delete: Arc::new(|_| 0usize),
        confirm_probe: Arc::new(move |_tool, _sid, _stamp| {
            // tracked 路径已改用 opened_probe + readback 认 SID：普通 confirm_probe
            // 不得被调用（只计数，恒 false，误用即零调用断言失败）。
            confirm_calls_for_probe.fetch_add(1, Ordering::SeqCst);
            false
        }),
        dialog_probe: Arc::new(move |_, _| {
            dialog_calls_for_probe.fetch_add(1, Ordering::SeqCst);
            None
        }),
        screen_probe: Arc::new(move |_, _| {
            // tracked 路径禁止经通用屏读（必须走 `strict_screen`）：这里只计数，
            // 恒返回「读不到」，任何误用都会在零调用断言里暴露。
            screen_probe_calls_for_state.fetch_add(1, Ordering::SeqCst);
            None
        }),
        capability_table: multi_agents_manager_lib::inject::capability::new_table(),
        create_hub: Arc::new(hub),
        home_source: Box::new(|| None),
        ui_config_source: Box::new(|| None),
        subagent_source: std::collections::HashMap::new(),
        subagent_message_source: std::collections::HashMap::new(),
        codex_control: multi_agents_manager_lib::remote::codex_ipc::CodexControlHub::disabled_arc(),
        dsh_control: multi_agents_manager_lib::services::dsh_control::disabled_arc(),
        dsh_console_mount: None,
        dsh_console_upstream_source: None,
        dsh_auto_adapt_source: Arc::new(|| true),
        desktop_language: Default::default(),
        opencode_native: Arc::new(native),
    });
    let app = router(state.clone());
    Fixture {
        state,
        app,
        store,
        spawner,
        injector,
        strict_texts,
        strict_keys,
        strict_screen_calls,
        screen_probe_calls,
        launch_requests,
        locate_roots,
        locate_scopes,
        locate_calls,
        track_confirm_calls,
        opened_calls,
        observer_calls,
        readback_calls,
        confirm_calls,
        projection_calls,
        dialog_calls,
    }
}

/// 常规成功装配：idle 两读 + locator 恒 Found(本次根)。
fn successful_fixture(store: DeviceStore, discovery_home: PathBuf) -> Fixture {
    build_fixture(
        store,
        discovery_home,
        found_session(
            ScreenScript::idle_twice(),
            LocateScript::found(LAUNCHED_ROOT_PID),
        ),
    )
}

fn cookie(id: &str) -> String {
    format!("mam_device={id}")
}

async fn post_create(f: &Fixture, device: &str, body: Value) -> (StatusCode, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/m/api/v1/session-create")
        .header("content-type", "application/json")
        .header("cookie", cookie(device))
        .body(Body::from(body.to_string()))
        .unwrap();
    call(&f.app, request).await
}

async fn status_of(f: &Fixture, device: &str, task_id: u64) -> (StatusCode, String) {
    let request = Request::builder()
        .method("GET")
        .uri(format!("/m/api/v1/session-create/status?taskId={task_id}"))
        .header("cookie", cookie(device))
        .body(Body::empty())
        .unwrap();
    call(&f.app, request).await
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.expect("路由调用");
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

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("响应不是 JSON: {error}: {text}"))
}

/// 等待任务收敛终态（20s 上限；pacer 是 no-op，正常毫秒级）。
async fn wait_terminal(state: &Arc<RemoteState>, task_id: u64) -> CreateTaskShared {
    for _ in 0..4000 {
        if let Some(task) = state.create_hub.snapshot(task_id) {
            if task.phase == "done" || task.phase == "failed" {
                return task;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("任务 {task_id} 未在 20s 内到达终态");
}

/// 持久意向行计数（key 形态与 `reserve_window_intent` 一致：`window:<requestId>`）。
fn intent_rows(store: &DeviceStore, device: &str, request_id: &str) -> i64 {
    store.with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM opencode_native_directory_intents
             WHERE device_id = ?1 AND request_id = ?2",
            rusqlite::params![device, format!("window:{request_id}")],
            |row| row.get(0),
        )
        .expect("读新建意向表")
    })
}

fn count_rows(store: &DeviceStore, table: &str) -> i64 {
    store.with(|conn| {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("读表计数")
    })
}

fn canonical_request_dir(dir: &StdPath) -> String {
    std::fs::canonicalize(dir)
        .expect("项目目录 realpath")
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string()
}

/// 负例零写：不得经通用注入器/严格缝注入文本或按键、不得走弹窗处置、不得写动作
/// 账本或旧发送队列，也不得经旧终端启动器再开窗。
fn assert_zero_send_paths(f: &Fixture) {
    assert_eq!(f.injector.text_count(), 0, "该路径不得经通用注入器发文本");
    assert_eq!(f.injector.key_count(), 0, "该路径不得经通用注入器发按键");
    assert_eq!(
        f.strict_texts.lock().unwrap().len(),
        0,
        "该路径不得经严格文本缝发文本"
    );
    assert_eq!(
        f.strict_keys.lock().unwrap().len(),
        0,
        "该路径不得经严格按键缝发按键"
    );
    assert_eq!(
        f.dialog_calls.load(Ordering::SeqCst),
        0,
        "该路径不得进入弹窗处置"
    );
    assert_eq!(
        f.screen_probe_calls.load(Ordering::SeqCst),
        0,
        "tracked 路径不得经通用 screen_probe 读屏"
    );
    assert_eq!(f.spawner.calls(), 0, "共享新建不得再经旧终端启动器起窗");
    assert_eq!(
        count_rows(&f.store, "opencode_native_actions"),
        0,
        "不得写原生动作账本"
    );
    assert_eq!(
        count_rows(&f.store, "inject_queue"),
        0,
        "不得进入旧发送队列"
    );
}

/// D21 负例共同断言：预检拒绝不得留下任务占位、窗口意向、起窗或任何严格写。
fn assert_prelaunch_rejected_with_zero_side_effects(
    f: &Fixture,
    store: &DeviceStore,
    device: &str,
    request_id: &str,
) {
    assert_eq!(f.launch_requests().len(), 0, "预检拒绝不得起窗");
    assert_zero_send_paths(f);
    assert!(
        f.state.create_hub.tasks.lock().unwrap().is_empty(),
        "预检拒绝不得占用创建任务簿"
    );
    assert_eq!(
        intent_rows(store, device, request_id),
        0,
        "预检拒绝不得写窗口意向"
    );
    assert!(
        f.projection_calls.lock().unwrap().is_empty(),
        "预检拒绝不得进入视图投影"
    );
}

/// 断言路径未被创建：`symlink_metadata` 不跟随最后的链接，`NotFound` 才是零落盘。
fn assert_not_created(path: &StdPath) {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => panic!(
            "路径不得被创建：{}（file_type={:?}）",
            path.display(),
            metadata.file_type()
        ),
        Err(error) => assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "读取路径状态失败（{}）：{error}",
            path.display()
        ),
    }
}

/// 断言起窗前拒绝回执：400 + 精确 reasonCode + 原 requestId + 可重试标记。
fn assert_prelaunch_reject_response(body: &str, request_id: &str, reason_code: &str) {
    let response = parse_json(body);
    assert_eq!(response["error"], json!("bad_request"), "{body}");
    assert_eq!(response["reasonCode"], json!(reason_code), "{body}");
    assert_eq!(response["requestId"], json!(request_id), "{body}");
    assert_eq!(
        response["retryableBeforeLaunch"],
        json!(true),
        "明确未起窗的拒绝必须携带 true：{body}"
    );
}

/// 同 [`assert_prelaunch_reject_response`]，但允许实现以多个诚实理由码收口
/// （例如 junction 真身不可核验时 blacklisted / directory_unresolved 皆成立）。
fn assert_prelaunch_reject_response_any(body: &str, request_id: &str, reason_codes: &[&str]) {
    let response = parse_json(body);
    assert_eq!(response["error"], json!("bad_request"), "{body}");
    let actual = response["reasonCode"].as_str().unwrap_or("<missing>");
    assert!(
        reason_codes.contains(&actual),
        "拒绝理由码必须是 {reason_codes:?} 之一，实得 {actual}：{body}"
    );
    assert_eq!(response["requestId"], json!(request_id), "{body}");
    assert_eq!(
        response["retryableBeforeLaunch"],
        json!(true),
        "明确未起窗的拒绝必须携带 true：{body}"
    );
}

/// 成功交付的共同断言：launcher 恰一次、旧启动器/通用注入器零次、恰一次文本经
/// **严格缝**发往 locator 确认的同一 PID，且任务以真实 SID 收敛。
async fn assert_single_delivery(f: &Fixture, task_id: u64, expected_text: &str) {
    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(
        task.phase, "done",
        "共享新建应以真实 SID 收敛 done（detail={:?}）",
        task.detail
    );
    assert_eq!(
        task.session_id.as_deref(),
        Some(SESSION_ID),
        "done 必须携带本次物化的真实 sessionId，不得用起窗冒充成功"
    );
    let projections = f.projection_calls.lock().unwrap().clone();
    assert!(
        projections
            .iter()
            .any(|(sid, pid, created)| sid == SESSION_ID
                && *pid == LAUNCHED_ROOT_PID
                && *created == LAUNCHED_ROOT_FILETIME),
        "done 前必须用原 SID 和本次窗口代际调用普通视图投影缝：{projections:?}"
    );
    let requests = f.launch_requests();
    assert_eq!(requests.len(), 1, "共享新建必须且只能受控直起一次");
    assert_eq!(
        f.spawner.calls(),
        0,
        "共享新建不得同时经旧终端启动器再开一个窗口"
    );
    assert!(
        f.locate_calls.load(Ordering::SeqCst) >= 1,
        "发包前必须经 locator 确认本次根"
    );
    assert!(
        f.track_confirm_calls.load(Ordering::SeqCst) >= 1,
        "发包前必须经 confirm_target 复核本次根/目标代际"
    );

    let strict = f.strict_texts();
    assert_eq!(
        strict
            .iter()
            .map(|record| record.text.as_str())
            .collect::<Vec<_>>(),
        vec![expected_text],
        "必须且只能经严格缝向本次新窗口发送一次首句"
    );
    assert_eq!(
        strict[0].pid, LAUNCHED_ROOT_PID,
        "严格文本缝 PID 必须是 locator 确认的本次根进程"
    );
    assert_eq!(
        strict[0].created_ms, LAUNCHED_ROOT_FILETIME,
        "严格文本缝必须携带已确认目标的精确创建代际"
    );
    assert_eq!(
        strict[0].committed_ms, STRICT_TEXT_COMMITTED_MS,
        "严格文本缝必须返回「已提交 Enter」的正 epoch ms，供回读边界使用"
    );
    assert!(
        strict[0].committed_ms > 0,
        "提交时刻必须是正数 epoch ms：{}",
        strict[0].committed_ms
    );
    assert_eq!(
        f.injector.text_count(),
        0,
        "tracked 路径不得同时经通用注入器重发"
    );
    assert_eq!(
        f.injector.key_count(),
        0,
        "tracked 路径不得经通用注入器发键"
    );
    assert_eq!(
        f.strict_keys.lock().unwrap().len(),
        0,
        "正常路径无弹窗处置，严格按键缝必须零次"
    );
    // 读屏：tracked 路径必须走严格缝，且 pid/代际恒为本次目标。
    let screen_reads = f.strict_screen_reads();
    assert!(
        !screen_reads.is_empty(),
        "tracked 路径必须经 strict_screen 读屏"
    );
    assert!(
        screen_reads
            .iter()
            .all(|(pid, created)| *pid == LAUNCHED_ROOT_PID && *created == LAUNCHED_ROOT_FILETIME),
        "strict_screen 只允许以本次已核验 pid + 精确创建代际读屏：{screen_reads:?}"
    );
    assert_eq!(
        f.screen_probe_calls.load(Ordering::SeqCst),
        0,
        "tracked 路径不得经通用 screen_probe 读屏"
    );

    // 归属证据：tracked 路径不得再走普通 confirm_probe，必须经 readback 回读。
    assert_eq!(
        f.confirm_calls.load(Ordering::SeqCst),
        0,
        "tracked 路径已改用 opened_probe + readback，不得调用普通 confirm_probe"
    );
    let readbacks = f.readback_calls();
    assert!(!readbacks.is_empty(), "物化必须经 readback 取本次会话证据");
    for (sid, cutoff) in &readbacks {
        assert_eq!(sid, SESSION_ID, "readback 只允许核已被观察证实的 SID");
        assert!(
            *cutoff > 0,
            "readback 的派发边界必须是正数 epoch ms：{cutoff}"
        );
    }
}

/// 空白首句：服务端按默认 `hi` 发送，恰一次；任务以真实 SID 收敛。
#[tokio::test]
async fn windows_session_create_opencode_shared_default_hi_sends_once_with_real_session() {
    let project = TempProject::new("win-shared-default-hi");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_device(&store, OTHER_DEVICE_ID, "另一台设备");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));
    let dir = project.display();

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": dir,
            "requestId": "req-shared-hi",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "空白首句应受理：{text}");
    let task_id = parse_json(&text)["taskId"]
        .as_u64()
        .expect("回执必须带 taskId");

    assert_single_delivery(&f, task_id, "hi").await;

    // 受控直起载荷：冻结入口 + 固定 argv + 已校验目标目录（trim + canonicalize 真值）。
    let expected_dir = canonical_request_dir(&project.path);
    let requests = f.launch_requests();
    assert_eq!(
        requests[0].launch_entry,
        frozen_launch_entry(),
        "launcher 必须收到请求期冻结的绝对入口，不得按裸名二次搜索"
    );
    assert_eq!(
        requests[0].args,
        Vec::<String>::new(),
        "Windows OpenCode 必须以裸命令启动，固定 argv 不得含 --standalone 或首句"
    );
    assert_eq!(
        requests[0].cwd, expected_dir,
        "起窗 cwd 必须是被校验的目标目录"
    );

    // locator 作用域：期望程序 = 同一冻结入口；cwd = 同一目标目录。
    let scopes = f.locate_scopes();
    assert!(!scopes.is_empty(), "locator 必须被调用");
    for (expected_program, cwd) in &scopes {
        assert_eq!(
            expected_program,
            &frozen_launch_entry(),
            "locator 期望程序必须与冻结入口一致"
        );
        assert_eq!(cwd, &expected_dir, "locator cwd 必须是被校验的目标目录");
    }
    let roots = f.locate_roots.lock().unwrap().clone();
    assert!(
        roots.iter().all(|root| root.pid == LAUNCHED_ROOT_PID
            && root.created_ms == LAUNCHED_ROOT_CREATED_MS
            && root.root_creation_filetime == Some(LAUNCHED_ROOT_FILETIME)),
        "locator 必须拿到 launcher 返回的同一根锚（pid + 创建代际）：{roots:?}"
    );

    // 观察缝：必须以本次目标的 pid + 精确代际核对候选 SID。
    let observed = f.opened_calls.lock().unwrap().clone();
    assert!(
        !observed.is_empty(),
        "物化必须经 opened_probe 核对本次窗口归属"
    );
    assert!(
        observed.iter().all(
            |(pid, created, _)| *pid == LAUNCHED_ROOT_PID && *created == LAUNCHED_ROOT_FILETIME
        ),
        "opened_probe 必须收到本次目标的 pid 与精确创建代际：{observed:?}"
    );

    // 缺原 requestId 的旧快照不得暴露 SID；绑定原 ID 后才可读取。
    let (status, text) = status_of(&f, DEVICE_ID, task_id).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(parse_json(&text)["sessionId"].is_null(), "{text}");
    let request = Request::builder()
        .uri(format!(
            "/m/api/v1/session-create/status?taskId={task_id}&requestId=req-shared-hi"
        ))
        .header("cookie", cookie(DEVICE_ID))
        .body(Body::empty())
        .unwrap();
    let (status, text) = call(&f.app, request).await;
    assert_eq!(status, StatusCode::OK, "属主应能读回任务：{text}");
    let view = parse_json(&text);
    assert_eq!(view["phase"], json!("done"), "{text}");
    assert_eq!(view["requestId"], json!("req-shared-hi"), "{text}");
    assert_eq!(view["sessionId"], json!(SESSION_ID), "{text}");
    let (status, text) = status_of(&f, OTHER_DEVICE_ID, task_id).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "非属主不得读取任务：{text}");
}

/// 人造登记服务，仅用于协调器的归属和调用顺序测试。
fn managed_service_fixture() -> CreateManagedPin {
    CreateManagedPin {
        service_creation: 133_444_000_000_000_123,
        descriptor: ServiceDescriptor {
            runtime: RuntimeKey {
                service_id: "fixture-managed-a".into(),
                pid: 7100,
                started_at_ms: 1_700_000_000_000,
            },
            endpoint: "http://127.0.0.1:1".parse().unwrap(),
            password: "fixture-only".into(),
            version: "2.4.3".into(),
            explicit: false,
        },
    }
}

/// 类型化视图仅驱动协调器测试，不代表生产 NativeHub::view 的真实链路。
fn projected_first_message_fixture(sid: &str, text: &str) -> PublicNativeView {
    PublicNativeView {
        message_ids: Default::default(),
        session_id: sid.into(),
        model: None,
        service_id: Some("fixture-managed-a".into()),
        service_pid: Some(7100),
        service_url: Some("http://127.0.0.1:1".into()),
        directory: None,
        binding_required: false,
        desktop_bound: true,
        binding_token: String::new(),
        revision: 1,
        complete: true,
        partial_reason: None,
        capabilities: Default::default(),
        read_capabilities: Default::default(),
        messages: vec![SessionMessage {
            event_id: None,
            seq: 0,
            role: "user".into(),
            kind: "user".into(),
            content: text.into(),
            ts: Some(STRICT_TEXT_COMMITTED_MS),
            tool_name: None,
            tool_args: None,
            collapsed: false,
            media: Vec::new(),
            blocks: Vec::new(),
        }],
        pending: Vec::new(),
        pending_unavailable: None,
        forms_unavailable: None,
        permissions_unavailable: None,
        inbox: Vec::new(),
        runtime_state: "ready".into(),
        permission_rules: Vec::new(),
        permission_rules_known: true,
        files: Default::default(),
        tool_call_ids: Default::default(),
        capability_revision: None,
        object_revision: None,
        question_answers: Default::default(),
    }
}

/// 未登记服务时不得把首句交给任何窗口；隔离 NativeHub 不读取真实登记文件。
#[tokio::test]
async fn windows_session_create_opencode_missing_managed_service_never_sends_first_message() {
    let project = TempProject::new("win-shared-no-managed-service");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = build_fixture_configured(
        store,
        project.path.join("isolated-discovery"),
        found_session(
            ScreenScript::idle_twice(),
            LocateScript::found(LAUNCHED_ROOT_PID),
        ),
        |hub| hub.prepare_managed = Box::new(|_, _| Err("fixture: no registered service".into())),
    );

    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-no-managed-service",
            "firstMessage": "没有登记服务不能发送",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "应受理任务并报告失败：{body}");
    let task_id = parse_json(&body)["taskId"].as_u64().expect("taskId");
    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(
        task.phase, "failed",
        "缺登记服务不得成功：{:?}",
        task.detail
    );
    assert_eq!(task.session_id, None, "缺登记服务不得返回 SID");
    assert_zero_send_paths(&f);
    assert_eq!(f.launch_requests().len(), 0, "缺登记服务必须在起窗前失败");
}

/// 本次窗口连到私有服务时，已登记的 A 不能为该窗口背书。
#[tokio::test]
async fn windows_session_create_opencode_foreign_service_window_never_sends() {
    let project = TempProject::new("win-shared-foreign-peer");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let checks = Arc::new(AtomicUsize::new(0));
    let checks_in_fixture = checks.clone();
    let f = build_fixture_configured(
        store,
        project.path.join("isolated-discovery"),
        found_session(
            ScreenScript::idle_twice(),
            LocateScript::found(LAUNCHED_ROOT_PID),
        ),
        move |hub| {
            hub.verify_managed_window = Box::new(move |_, service, target, _| {
                checks_in_fixture.fetch_add(1, Ordering::SeqCst);
                assert_eq!(service.descriptor.runtime.service_id, "fixture-managed-a");
                assert_eq!(target.pid, LAUNCHED_ROOT_PID);
                Err("fixture: window connected to foreign private service".into())
            });
        },
    );
    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode", "projectPath": project.display(),
            "requestId": "req-foreign-peer", "firstMessage": "不可发往私有服务"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let task_id = parse_json(&body)["taskId"].as_u64().expect("taskId");
    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(task.phase, "failed", "错服务必须失败：{:?}", task.detail);
    assert_eq!(task.session_id, None);
    assert!(checks.load(Ordering::SeqCst) >= 1, "必须核验窗口服务");
    assert_eq!(f.launch_requests().len(), 1);
    assert_zero_send_paths(&f);
}

/// 首次归属检查成功后服务换代，模拟 Enter 紧前检查必须阻止提交。
#[tokio::test]
async fn windows_session_create_opencode_generation_change_before_enter_never_sends() {
    let project = TempProject::new("win-shared-generation-change");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let checks = Arc::new(AtomicUsize::new(0));
    let checks_in_fixture = checks.clone();
    let f = build_fixture_configured(
        store,
        project.path.join("isolated-discovery"),
        found_session(
            ScreenScript::idle_twice(),
            LocateScript::found(LAUNCHED_ROOT_PID),
        ),
        move |hub| {
            hub.verify_managed_window = Box::new(move |_, _, _, _| {
                if checks_in_fixture.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(())
                } else {
                    Err("fixture: service generation changed".into())
                }
            });
        },
    );
    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode", "projectPath": project.display(),
            "requestId": "req-generation-change", "firstMessage": "换代不能提交"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let task_id = parse_json(&body)["taskId"].as_u64().expect("taskId");
    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(task.phase, "failed", "换代必须失败：{:?}", task.detail);
    assert_eq!(task.session_id, None);
    assert!(checks.load(Ordering::SeqCst) >= 2, "必须在 Enter 前复核");
    assert_eq!(f.launch_requests().len(), 1);
    assert_zero_send_paths(&f);
}

/// 交接后复核登记代际失败时，已经提交的首句不可补发或重新起窗。
#[tokio::test]
async fn windows_session_create_opencode_generation_failure_after_handoff_never_redelivers() {
    let project = TempProject::new("win-shared-post-handoff-generation");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let calls = Arc::new(AtomicUsize::new(0));
    let recorded = calls.clone();
    let f = build_fixture_configured(
        store,
        project.path.join("isolated-discovery"),
        found_session(
            ScreenScript::idle_twice(),
            LocateScript::found(LAUNCHED_ROOT_PID),
        ),
        move |hub| {
            hub.verify_managed_generation = Box::new(move |_, service, _| {
                assert_eq!(service.descriptor.runtime.service_id, "fixture-managed-a");
                recorded.fetch_add(1, Ordering::SeqCst);
                Err("fixture: service generation changed after handoff".into())
            });
        },
    );
    let request = json!({
        "tool": "opencode", "projectPath": project.display(),
        "requestId": "req-post-handoff-generation", "firstMessage": "交接后的首句"
    });
    let (status, body) = post_create(&f, DEVICE_ID, request.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let task_id = parse_json(&body)["taskId"].as_u64().expect("taskId");
    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(
        task.phase, "failed",
        "交接后换代不可确认：{:?}",
        task.detail
    );
    assert_eq!(task.session_id, None);
    assert!(!task.retryable_before_launch, "已起窗不可标为起窗前失败");
    assert!(calls.load(Ordering::SeqCst) >= 1, "必须核验登记服务代际");
    assert_eq!(f.strict_texts().len(), 1, "交接已提交首句一次");
    assert_eq!(f.launch_requests().len(), 1);
    let (status, body) = post_create(&f, DEVICE_ID, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(parse_json(&body)["taskId"].as_u64(), Some(task_id));
    assert_eq!(f.strict_texts().len(), 1, "未知结果不得补发");
    assert_eq!(f.launch_requests().len(), 1, "未知结果不得二次起窗");
}

/// 发送后普通视图不可用或证据不匹配时，只能保持未知，不得补发或二次起窗。
#[tokio::test]
async fn windows_session_create_opencode_unconfirmed_projection_never_redelivers() {
    for case in ["unavailable", "wrong-sid", "old-message"] {
        let project = TempProject::new(&format!("win-shared-projection-{case}"));
        let store = DeviceStore::memory();
        seed_device(&store, DEVICE_ID, "共享新建测试手机");
        seed_policy_off(&store);
        let calls = Arc::new(AtomicUsize::new(0));
        let recorded = calls.clone();
        let f = build_fixture_configured(
            store,
            project.path.join("isolated-discovery"),
            found_session(
                ScreenScript::idle_twice(),
                LocateScript::found(LAUNCHED_ROOT_PID),
            ),
            move |hub| {
                hub.project_created_window = Box::new(move |_, sid, target, device_id| {
                    assert_eq!(device_id, DEVICE_ID, "投影必须使用发起创建的设备身份");
                    recorded.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(target.pid, LAUNCHED_ROOT_PID);
                    match case {
                        "unavailable" => Err("fixture: ordinary view unavailable".into()),
                        "wrong-sid" => Ok((
                            projected_first_message_fixture("ses-foreign", "本次首句"),
                            "test-window-identity".to_string(),
                        )),
                        _ => {
                            let mut view = projected_first_message_fixture(sid, "旧首句");
                            let mut later = view.messages[0].clone();
                            later.seq = 1;
                            later.content = "本次首句".into();
                            view.messages.push(later);
                            Ok((view, "test-window-identity".to_string()))
                        }
                    }
                });
            },
        );
        let request = json!({
            "tool": "opencode", "projectPath": project.display(),
            "requestId": format!("req-projection-{case}"), "firstMessage": "本次首句"
        });
        let (status, body) = post_create(&f, DEVICE_ID, request.clone()).await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
        let task_id = parse_json(&body)["taskId"].as_u64().expect("taskId");
        let task = wait_terminal(&f.state, task_id).await;
        assert_eq!(
            task.phase, "failed",
            "{case}: 不可确认必须失败：{:?}",
            task.detail
        );
        assert_eq!(task.session_id, None, "{case}: 不得返回未确认 SID");
        assert!(
            !task.retryable_before_launch,
            "{case}: 已起窗不可当作未起窗重试"
        );
        assert!(
            calls.load(Ordering::SeqCst) >= 1,
            "{case}: 必须实际请求视图"
        );
        assert_eq!(f.strict_texts().len(), 1, "{case}: 首句已提交一次");
        assert_eq!(f.launch_requests().len(), 1, "{case}: 只起窗一次");
        let (status, body) = post_create(&f, DEVICE_ID, request).await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
        assert_eq!(parse_json(&body)["taskId"].as_u64(), Some(task_id));
        assert_eq!(f.strict_texts().len(), 1, "{case}: 不得补发");
        assert_eq!(f.launch_requests().len(), 1, "{case}: 不得二次起窗");
    }
}

/// 显式首句：原样透传，恰一次送达同一新窗口。
#[tokio::test]
async fn windows_session_create_opencode_shared_explicit_first_message_sends_once() {
    let project = TempProject::new("win-shared-explicit");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-explicit",
            "firstMessage": "先帮我看看",
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "共享生命周期必须接受显式首句（旧 opencode_window_only 400 已废止）：{text}"
    );
    let task_id = parse_json(&text)["taskId"]
        .as_u64()
        .expect("回执必须带 taskId");

    assert_single_delivery(&f, task_id, "先帮我看看").await;
}

/// 同目录旧会话 + 相同 `hi`：戳匹配也不得认成功——必须由本次窗口的 Opened
/// 观察确认 SID。旧会话候选被跳过，只有本次 SID 落 done。
#[tokio::test]
async fn windows_session_create_opencode_shared_old_same_dir_session_is_not_confirmed_by_same_hi() {
    let project = TempProject::new("win-shared-old-session");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);

    // 发现表把旧会话排在本次会话之前；两者戳都匹配（同 `hi`）。
    let f = build_fixture(
        store.clone(),
        project.path.join("discovery-home"),
        FixtureOptions {
            screens: ScreenScript::idle_twice(),
            locate: LocateScript::found(LAUNCHED_ROOT_PID),
            discoverer: Box::new(|_, _, _| {
                vec![OLD_SESSION_ID.to_string(), SESSION_ID.to_string()]
            }),
            // 旧会话与本次会话都「创建晚于根锚、正文=hi」：区分只能靠 opened_probe。
            readback: Arc::new(|_sid, _cutoff, sent_text| {
                Ok(sent_text.map(|text| NewSessionEvidence {
                    session_created_ms: Some(LAUNCHED_ROOT_CREATED_MS as i64 + 1_000),
                    first_user_text_after: Some(text.to_string()),
                }))
            }),
            opened: Arc::new(|_pid, _created, sid| (sid == SESSION_ID).then_some(true)),
            track_confirm: Arc::new(|_, _| true),
            observer_ready: Arc::new(|_, _| true),
            launch_error: None,
        },
    );

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-old-session",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

    assert_single_delivery(&f, task_id, "hi").await;
    let observed = f.opened_sids();
    assert!(
        observed.contains(&OLD_SESSION_ID.to_string()),
        "旧会话候选必须被 opened_probe 检视过：{observed:?}"
    );
    let task = f.state.create_hub.snapshot(task_id).expect("任务快照");
    assert_ne!(
        task.session_id.as_deref(),
        Some(OLD_SESSION_ID),
        "同目录旧会话即使同 hi 也绝不能成为本次新建结果"
    );
}

/// 观察缺失（`None`）或指向别的会话（`Some(false)`）：即使候选 SID 的戳匹配，
/// 也不得落 done——如实失败且首句只发一次（不重发、不猜 SID）。
#[tokio::test]
async fn windows_session_create_opencode_shared_unobserved_or_foreign_observation_never_confirms() {
    for (tag, observed) in [("none", None::<bool>), ("false", Some(false))] {
        let project = TempProject::new(&format!("win-shared-observation-{tag}"));
        let store = DeviceStore::memory();
        seed_device(&store, DEVICE_ID, "共享新建测试手机");
        seed_policy_off(&store);
        let f = build_fixture(
            store.clone(),
            project.path.join("discovery-home"),
            FixtureOptions {
                screens: ScreenScript::idle_twice(),
                locate: LocateScript::found(LAUNCHED_ROOT_PID),
                discoverer: Box::new(|_, _, _| vec![SESSION_ID.to_string()]),
                // 回读证据本身完全正常；区分只能靠归属观察（None/Some(false)）。
                readback: Arc::new(|_sid, _cutoff, sent_text| {
                    Ok(sent_text.map(|text| NewSessionEvidence {
                        session_created_ms: Some(LAUNCHED_ROOT_CREATED_MS as i64 + 1_000),
                        first_user_text_after: Some(text.to_string()),
                    }))
                }),
                opened: Arc::new(move |_pid, _created, _sid| observed),
                track_confirm: Arc::new(|_, _| true),
                observer_ready: Arc::new(|_, _| true),
                launch_error: None,
            },
        );

        let (status, text) = post_create(
            &f,
            DEVICE_ID,
            json!({
                "tool": "opencode",
                "projectPath": project.display(),
                "requestId": format!("req-shared-observation-{tag}"),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{tag}: {text}");
        let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

        let task = wait_terminal(&f.state, task_id).await;
        assert_eq!(
            task.phase, "failed",
            "{tag}: 观察未确认归属必须如实失败，不得把同 hi 旧记录当本次会话：detail={:?}",
            task.detail
        );
        assert_eq!(task.session_id, None, "{tag}: 失败不得携带会话 ID");
        let strict = f.strict_texts();
        assert_eq!(strict.len(), 1, "{tag}: 首句恰一次，失败不得重发");
        assert_eq!(
            strict[0].pid, LAUNCHED_ROOT_PID,
            "{tag}: 首句仍只发本次根进程"
        );
        assert_eq!(
            strict[0].created_ms, LAUNCHED_ROOT_FILETIME,
            "{tag}: 严格缝必须携带已确认目标的精确创建代际"
        );
        assert_eq!(f.injector.text_count(), 0, "{tag}: 不得经通用注入器重发");
    }
}

/// P1 回读证据不足：观察已确认本次 SID，但会话创建早于本次根锚 / 创建时刻未知 /
/// 无派发后正文 / 正文对不上 / 无会话行 / 库不可读——一律不得落 done。
/// 每个分支只改一项证据，其余照常，保证失败归因唯一。
#[tokio::test]
async fn windows_session_create_opencode_shared_insufficient_readback_evidence_never_confirms() {
    #[derive(Clone, Copy)]
    enum Evidence {
        StaleCreation,
        UnknownCreation,
        NoMessage,
        ForeignMessage,
        NoRow,
        ReadError,
    }

    for (tag, evidence_case) in [
        ("stale-creation", Evidence::StaleCreation),
        ("unknown-creation", Evidence::UnknownCreation),
        ("no-message", Evidence::NoMessage),
        ("foreign-message", Evidence::ForeignMessage),
        ("no-row", Evidence::NoRow),
        ("read-error", Evidence::ReadError),
    ] {
        let project = TempProject::new(&format!("win-shared-evidence-{tag}"));
        let store = DeviceStore::memory();
        seed_device(&store, DEVICE_ID, "共享新建测试手机");
        seed_policy_off(&store);
        let f = build_fixture(
            store.clone(),
            project.path.join("discovery-home"),
            FixtureOptions {
                screens: ScreenScript::idle_twice(),
                locate: LocateScript::found(LAUNCHED_ROOT_PID),
                discoverer: Box::new(|_, _, _| vec![SESSION_ID.to_string()]),
                // 观察恒确认；只有回读证据按 tag 变形。
                opened: Arc::new(|_pid, _created, _sid| Some(true)),
                readback: Arc::new(move |_sid, _cutoff, sent_text| match evidence_case {
                    // 会话创建早于本次起窗锚：必是历史旧会话。
                    Evidence::StaleCreation => Ok(Some(NewSessionEvidence {
                        session_created_ms: Some(LAUNCHED_ROOT_CREATED_MS as i64 - 60_000),
                        first_user_text_after: sent_text.map(str::to_string),
                    })),
                    // 创建时刻未知：无法证明是本次新会话。
                    Evidence::UnknownCreation => Ok(Some(NewSessionEvidence {
                        session_created_ms: None,
                        first_user_text_after: sent_text.map(str::to_string),
                    })),
                    // 派发边界之后没有 user 正文。
                    Evidence::NoMessage => Ok(Some(NewSessionEvidence {
                        session_created_ms: Some(LAUNCHED_ROOT_CREATED_MS as i64 + 1_000),
                        first_user_text_after: None,
                    })),
                    // 派发后有正文但不是本次注入文本（旧 `hi` / 别人写的）。
                    Evidence::ForeignMessage => Ok(Some(NewSessionEvidence {
                        session_created_ms: Some(LAUNCHED_ROOT_CREATED_MS as i64 + 1_000),
                        first_user_text_after: Some("旧会话的 hi".to_string()),
                    })),
                    // 会话行不存在。
                    Evidence::NoRow => Ok(None),
                    // 库不可读：未知。
                    Evidence::ReadError => Err("OPENCODE_DB_COPY_FAIL: fixture".to_string()),
                }),
                track_confirm: Arc::new(|_, _| true),
                observer_ready: Arc::new(|_, _| true),
                launch_error: None,
            },
        );

        let (status, text) = post_create(
            &f,
            DEVICE_ID,
            json!({
                "tool": "opencode",
                "projectPath": project.display(),
                "requestId": format!("req-shared-evidence-{tag}"),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{tag}: {text}");
        let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

        let task = wait_terminal(&f.state, task_id).await;
        assert_eq!(
            task.phase, "failed",
            "{tag}: 回读证据不足必须如实失败，不得把旧会话/未知当成功：detail={:?}",
            task.detail
        );
        assert_eq!(task.session_id, None, "{tag}: 失败不得携带会话 ID");
        let strict = f.strict_texts();
        assert_eq!(strict.len(), 1, "{tag}: 首句恰一次，失败不得重发");
        assert_eq!(
            strict[0].pid, LAUNCHED_ROOT_PID,
            "{tag}: 首句仍只发本次根进程"
        );
        assert_eq!(
            strict[0].created_ms, LAUNCHED_ROOT_FILETIME,
            "{tag}: 严格缝必须携带已确认目标的精确创建代际"
        );
        assert_eq!(
            f.confirm_calls.load(Ordering::SeqCst),
            0,
            "{tag}: tracked 路径不得回退普通 confirm_probe"
        );
        let readbacks = f.readback_calls();
        assert!(!readbacks.is_empty(), "{tag}: 失败前必须真的读过证据");
        for (sid, cutoff) in &readbacks {
            assert_eq!(sid, SESSION_ID, "{tag}: readback 只核已证 SID");
            assert!(*cutoff > 0, "{tag}: cutoff 必须是正数：{cutoff}");
        }
    }
}

/// Pending 有界继续等：首次 Pending 不得发包，随后 Found 才恰一次发送。
#[tokio::test]
async fn windows_session_create_opencode_shared_pending_then_found_sends_once() {
    let project = TempProject::new("win-shared-pending-found");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = build_fixture(
        store.clone(),
        project.path.join("discovery-home"),
        found_session(
            ScreenScript::idle_twice(),
            LocateScript::pending_then_found(LAUNCHED_ROOT_PID),
        ),
    );

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-pending-found",
            "firstMessage": "等到目标再发",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

    assert_single_delivery(&f, task_id, "等到目标再发").await;
    assert!(
        f.locate_calls.load(Ordering::SeqCst) >= 2,
        "Pending 后必须再问一次 locator 才允许发包"
    );
}

/// Pending 持续到预算耗尽：有界失败、零文本零按键（不得把 Pending 当目标）。
#[tokio::test]
async fn windows_session_create_opencode_shared_pending_is_bounded_without_sending() {
    let project = TempProject::new("win-shared-pending-bounded");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = build_fixture(
        store.clone(),
        project.path.join("discovery-home"),
        found_session(
            ScreenScript::new(Vec::new()),
            LocateScript::always(LocateOutcome::Pending),
        ),
    );

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-pending-bounded",
            "firstMessage": "目标一直不出现",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(
        task.phase, "failed",
        "定位预算耗尽必须如实失败而非无限等待：detail={:?}",
        task.detail
    );
    assert_eq!(task.session_id, None, "失败不得携带会话 ID");
    assert_eq!(f.launch_requests().len(), 1, "定位失败前只允许起窗一次");
    assert!(
        f.locate_calls.load(Ordering::SeqCst) >= 2,
        "有界等待必须多次询问 locator，而不是一次 Pending 就下结论"
    );
    assert_zero_send_paths(&f);
}

/// 重复同 requestId：同进程命中同一任务、新 Hub 同库被持久占位拒绝；两种路径都
/// 不得二次起窗/二次发送。
#[tokio::test]
async fn windows_session_create_opencode_shared_duplicate_request_never_launches_or_sends_twice() {
    let project = TempProject::new("win-shared-duplicate");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));
    let body = json!({
        "tool": "opencode",
        "projectPath": project.display(),
        "requestId": "req-shared-dup",
    });

    let (status, text) = post_create(&f, DEVICE_ID, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");
    assert_single_delivery(&f, task_id, "hi").await;
    assert_eq!(f.launch_requests().len(), 1, "首次共享新建应恰起窗一次");

    // 同进程重复同 ID：命中同一任务，不再起窗/发送。
    let (status, text) = post_create(&f, DEVICE_ID, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "重复同 ID 应幂等回执：{text}");
    assert_eq!(
        parse_json(&text)["taskId"].as_u64(),
        Some(task_id),
        "重复同 ID 必须命中同一任务"
    );
    assert_eq!(f.launch_requests().len(), 1, "重复同 ID 不得第二次起窗");
    assert_eq!(f.strict_texts().len(), 1, "重复同 ID 不得第二次发送");
    assert_eq!(
        intent_rows(&store, DEVICE_ID, "req-shared-dup"),
        1,
        "持久意向必须恰一行"
    );

    // 进程重启等效：同库新 Hub 不再有内存任务，但持久占位必须拒绝同 ID 再起窗。
    let restarted = successful_fixture(store.clone(), project.path.join("discovery-home-restart"));
    let (status, text) = post_create(&restarted, DEVICE_ID, body).await;
    assert_eq!(status, StatusCode::CONFLICT, "重启后同 ID 必须拒绝：{text}");
    assert_eq!(
        parse_json(&text)["reasonCode"],
        json!("opencode_window_delivery_unknown"),
        "{text}"
    );
    assert_eq!(
        restarted.launch_requests().len(),
        0,
        "持久占位拒绝时不得起窗"
    );
    assert_eq!(restarted.strict_texts().len(), 0, "持久占位拒绝时不得发送");
    assert_eq!(
        intent_rows(&store, DEVICE_ID, "req-shared-dup"),
        1,
        "拒绝不得写第二行意向"
    );
}

/// 设备身份是查询边界，另一设备不能读取原设备的已确认会话。
#[tokio::test]
async fn windows_session_create_reconcile_is_scoped_to_device() {
    let project = TempProject::new("win-reconcile-device");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "原设备");
    seed_device(&store, OTHER_DEVICE_ID, "另一设备");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));
    let (status, text) = post_create(&f, DEVICE_ID, json!({
        "tool": "opencode", "projectPath": project.display(), "requestId": "req-reconcile-device"
    })).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_single_delivery(&f, parse_json(&text)["taskId"].as_u64().unwrap(), "hi").await;
    let restarted = successful_fixture(store, project.path.join("discovery-home-restart"));
    let request = Request::builder()
        .uri("/m/api/v1/session-create/request-status?requestId=req-reconcile-device")
        .header("cookie", cookie(OTHER_DEVICE_ID))
        .body(Body::empty())
        .unwrap();
    let (status, text) = call(&restarted.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let response = parse_json(&text);
    assert_eq!(response["status"], json!("unknown"), "{text}");
    let missing = Request::builder()
        .uri("/m/api/v1/session-create/request-status?requestId=req-reconcile-device")
        .header("cookie", cookie(DEVICE_ID))
        .body(Body::empty())
        .unwrap();
    // 另一个空库中同设备、同 ID 的缺行结果必须与跨设备查不到完全一致。
    let empty_store = DeviceStore::memory();
    seed_device(&empty_store, DEVICE_ID, "原设备");
    seed_policy_off(&empty_store);
    let empty = successful_fixture(empty_store, project.path.join("empty-home"));
    let (missing_status, missing_text) = call(&empty.app, missing).await;
    assert_eq!(missing_status, StatusCode::OK, "{missing_text}");
    assert_eq!(response, parse_json(&missing_text));
    assert_eq!(restarted.launch_requests().len(), 0);
    assert_eq!(restarted.strict_texts().len(), 0);
}

/// 旧版本只写入起窗占位，没有状态行；核对时必须保持未知。
#[tokio::test]
async fn windows_session_create_reconcile_legacy_placeholder_is_unknown() {
    let project = TempProject::new("win-reconcile-legacy");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "测试手机");
    seed_policy_off(&store);
    store.with(|conn| {
        conn.execute(
            "INSERT INTO opencode_native_directory_intents (device_id, request_id, intent_sha256) VALUES (?1, ?2, ?3)",
            rusqlite::params![DEVICE_ID, "window:req-legacy", &[0_u8; 32][..]],
        ).unwrap();
    });
    let f = successful_fixture(store, project.path.join("discovery-home"));
    let request = Request::builder()
        .uri("/m/api/v1/session-create/request-status?requestId=req-legacy")
        .header("cookie", cookie(DEVICE_ID))
        .body(Body::empty())
        .unwrap();
    let (status, text) = call(&f.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let response = parse_json(&text);
    assert_eq!(response["requestId"], json!("req-legacy"), "{text}");
    assert_eq!(response["status"], json!("unknown"), "{text}");
    assert!(response["sessionId"].is_null(), "{text}");
    assert!(response["windowIdentity"].is_null(), "{text}");
    assert_eq!(f.launch_requests().len(), 0);
    assert_eq!(f.strict_texts().len(), 0);
}

/// 完成后重建 Hub：通过设备和原 requestId 只读核对，不依赖已消失的 taskId。
#[tokio::test]
async fn windows_session_create_reconcile_confirmed_after_hub_restart() {
    let project = TempProject::new("win-reconcile-restart");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));
    let (status, text) = post_create(&f, DEVICE_ID, json!({
        "tool": "opencode", "projectPath": project.display(), "requestId": "req-reconcile-confirmed"
    })).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().unwrap();
    assert_single_delivery(&f, task_id, "hi").await;

    let restarted = successful_fixture(store, project.path.join("discovery-home-restart"));
    let request = Request::builder()
        .uri("/m/api/v1/session-create/request-status?requestId=req-reconcile-confirmed")
        .header("cookie", cookie(DEVICE_ID))
        .body(Body::empty())
        .unwrap();
    let (status, text) = call(&restarted.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let response = parse_json(&text);
    assert_eq!(
        response["requestId"],
        json!("req-reconcile-confirmed"),
        "{text}"
    );
    assert_eq!(response["status"], json!("confirmed"), "{text}");
    assert_eq!(response["sessionId"], json!(SESSION_ID), "{text}");
    assert_eq!(
        response["windowIdentity"],
        json!("test-window-identity"),
        "{text}"
    );
    assert_eq!(restarted.launch_requests().len(), 0);
    assert_eq!(restarted.strict_texts().len(), 0);
}

/// 旧 TUI 在场：同目录既有进程绝不可能成为首句目标（只认本次根锚）。
#[tokio::test]
async fn windows_session_create_opencode_shared_never_targets_preexisting_tui() {
    let project = TempProject::new("win-shared-old-tui");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-old-tui",
            "firstMessage": "不要发给旧窗口",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

    let task = wait_terminal(&f.state, task_id).await;
    assert!(
        task.phase == "done" || task.phase == "failed",
        "任务必须收敛终态：{task:?}"
    );
    for record in f.strict_texts() {
        assert_ne!(
            record.pid, OLD_TUI_PID,
            "首句绝不能发到既有旧 TUI（pid={}，text={}）",
            record.pid, record.text
        );
        assert_eq!(
            record.pid, LAUNCHED_ROOT_PID,
            "首句只允许发往本次 launcher 锚定的根进程"
        );
        assert_eq!(
            record.created_ms, LAUNCHED_ROOT_FILETIME,
            "严格缝必须携带本次根锚的精确创建代际"
        );
    }
    assert_eq!(f.injector.text_count(), 0, "不得经通用注入器发往任意 pid");
}

/// 窗口身份不可证（多义）：failed 且零文本零按键，不盲发。
#[tokio::test]
async fn windows_session_create_opencode_shared_ambiguous_window_writes_nothing() {
    let project = TempProject::new("win-shared-ambiguous");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = build_fixture(
        store.clone(),
        project.path.join("discovery-home"),
        found_session(
            ScreenScript::new(Vec::new()),
            LocateScript::always(LocateOutcome::Ambiguous),
        ),
    );

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-ambiguous",
            "firstMessage": "不可达窗口时不得盲发",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(
        task.phase, "failed",
        "多义窗口必须如实失败，不得假成功：detail={:?}",
        task.detail
    );
    assert_eq!(task.session_id, None, "失败不得携带会话 ID");
    assert_zero_send_paths(&f);
    assert_eq!(
        f.confirm_calls.load(Ordering::SeqCst),
        0,
        "未确认目标前不得进入物化确认"
    );
}

/// 根已消失/代际失配：failed 且零文本，不得把失败当成功，也不得盲发。
#[tokio::test]
async fn windows_session_create_opencode_shared_root_gone_fails_without_sending() {
    let project = TempProject::new("win-shared-root-gone");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = build_fixture(
        store.clone(),
        project.path.join("discovery-home"),
        found_session(
            ScreenScript::new(Vec::new()),
            LocateScript::always(LocateOutcome::RootGone),
        ),
    );

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-root-gone",
            "firstMessage": "新窗口未出现时不得盲发",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(
        task.phase, "failed",
        "根不可证必须如实失败：detail={:?}",
        task.detail
    );
    assert_eq!(task.session_id, None, "失败不得携带会话 ID");
    assert_eq!(f.launch_requests().len(), 1, "失败路径仍只起窗一次");
    assert_zero_send_paths(&f);
}

/// 物化在预算内有界等待：首句已在正确窗口发过恰一次，超时如实失败且不重发。
#[tokio::test]
async fn windows_session_create_opencode_shared_materialize_timeout_is_bounded_and_single_send() {
    let project = TempProject::new("win-shared-pending-timeout");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);

    let discover_calls = Arc::new(AtomicUsize::new(0));
    let discover_calls_for_fixture = discover_calls.clone();
    let f = build_fixture(
        store.clone(),
        project.path.join("discovery-home"),
        FixtureOptions {
            screens: ScreenScript::idle_twice(),
            locate: LocateScript::found(LAUNCHED_ROOT_PID),
            discoverer: Box::new(move |_, _, _| {
                discover_calls_for_fixture.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            }),
            // 发现表恒空：物化轮询只会走到「无候选」，不会进入证据判定。
            readback: Arc::new(|_, _, _| Ok(None)),
            opened: Arc::new(|_, _, _| Some(true)),
            track_confirm: Arc::new(|_, _| true),
            observer_ready: Arc::new(|_, _| true),
            launch_error: None,
        },
    );

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-pending",
            "firstMessage": "有界等待",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(
        task.phase, "failed",
        "物化预算内未上板必须如实失败而非无限等待：detail={:?}",
        task.detail
    );
    assert_eq!(task.session_id, None, "超时不得伪造会话 ID");
    assert_eq!(f.strict_texts().len(), 1, "首句恰一次，超时不得重发");
    assert_eq!(f.strict_keys.lock().unwrap().len(), 0, "共享新建零按键");
    assert_eq!(
        f.injector.text_count(),
        0,
        "tracked 路径不得经通用注入器重发"
    );
    assert!(
        discover_calls.load(Ordering::SeqCst) > 0,
        "应走过有界物化发现轮询"
    );
}

/// 同一 requestId 但目录/正文不同：拒绝为冲突，且不产生第二次起窗或发送。
#[tokio::test]
async fn windows_session_create_opencode_shared_same_request_other_payload_conflicts() {
    let project = TempProject::new("win-shared-same-id-other");
    let other = TempProject::new("win-shared-same-id-other-dir");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-same-id",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");
    assert_single_delivery(&f, task_id, "hi").await;

    // 同 ID + 不同目录：bad_request/conflict 皆可，但绝不能新建任务或再次发送。
    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": other.display(),
            "requestId": "req-shared-same-id",
            "firstMessage": "另一个正文",
        }),
    )
    .await;
    assert!(
        status == StatusCode::CONFLICT || status == StatusCode::BAD_REQUEST,
        "同 ID 异目录必须以冲突/拒绝收口，实得 {status}: {text}"
    );
    assert_eq!(f.launch_requests().len(), 1, "同 ID 异目录不得第二次起窗");
    assert_eq!(f.strict_texts().len(), 1, "同 ID 异目录不得第二次发送");
}

/// 运行前置观察器恒 false：窗口已由 launcher 拉起（由根锚证明），但任何严格写
/// （文本/按键/屏读）与物化观察都必须零次；任务如实失败且不可按「未起窗」重试。
#[tokio::test]
async fn windows_session_create_opencode_shared_observer_unavailable_fails_before_any_strict_write()
{
    let project = TempProject::new("win-shared-observer-unavailable");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = build_fixture(
        store.clone(),
        project.path.join("discovery-home"),
        FixtureOptions {
            screens: ScreenScript::idle_twice(),
            locate: LocateScript::found(LAUNCHED_ROOT_PID),
            discoverer: Box::new(|_, _, _| vec![SESSION_ID.to_string()]),
            opened: Arc::new(|_, _, _| Some(true)),
            readback: Arc::new(|_, _, _| Ok(None)),
            track_confirm: Arc::new(|_, _| true),
            // 生产前置恒不成立：窗口起来了，但观察器未确认首页。
            observer_ready: Arc::new(|_, _| false),
            launch_error: None,
        },
    );

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": project.display(),
            "requestId": "req-shared-observer-unavailable",
            "firstMessage": "观察器未就绪时不得盲发",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

    let task = wait_terminal(&f.state, task_id).await;
    assert_eq!(
        task.phase, "failed",
        "观察器未就绪必须如实失败：detail={:?}",
        task.detail
    );
    assert_eq!(task.session_id, None, "失败不得携带会话 ID");
    assert!(
        task.detail
            .as_deref()
            .is_some_and(|detail| detail.contains("CREATE_OBSERVER_UNAVAILABLE")),
        "失败现场必须写明观察器未就绪：{:?}",
        task.detail
    );
    assert!(
        !task.retryable_before_launch,
        "窗口已起，观察器失败不得冒充「起窗前失败」让用户重复起窗"
    );

    // 已起窗：launcher 恰一次，且请求确实被送达起窗段。
    let requests = f.launch_requests();
    assert_eq!(requests.len(), 1, "端点受理后必须已尝试起窗一次");
    assert_eq!(
        requests[0].launch_entry,
        frozen_launch_entry(),
        "起窗仍必须使用请求期冻结的绝对入口"
    );

    // 观察器探针只允许核对本次目标，且确实被询问过。
    let observer_reads = f.observer_reads();
    assert!(
        !observer_reads.is_empty(),
        "运行前置必须在严格写之前询问观察器就绪"
    );
    assert!(
        observer_reads
            .iter()
            .all(|(pid, created)| *pid == LAUNCHED_ROOT_PID && *created == LAUNCHED_ROOT_FILETIME),
        "观察器探针必须收到本次已核验 pid + 创建代际：{observer_reads:?}"
    );

    // 所有严格写为零；物化观察也不得开始。
    assert_zero_send_paths(&f);
    let screen_reads = f.strict_screen_reads();
    assert!(
        screen_reads.is_empty(),
        "观察器未就绪时不得开始严格屏读：{screen_reads:?}"
    );
    assert!(
        f.opened_sids().is_empty(),
        "观察器未就绪时不得进入物化归属观察"
    );

    // 真实 HTTP 状态回执：failed + 不可重试（窗口已起，不是起窗前失败）。
    let (status, text) = status_of(&f, DEVICE_ID, task_id).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let view = parse_json(&text);
    assert_eq!(view["phase"], json!("failed"), "{text}");
    assert_eq!(view["sessionId"], json!(null), "{text}");
    assert_eq!(
        view["retryableBeforeLaunch"],
        json!(false),
        "窗口已起时 retryableBeforeLaunch 必须为 false：{text}"
    );
}

/// `retryableBeforeLaunch` 只认「起窗前明确没拉起进程」：launcher `Err` 且文本以
/// `LAUNCH_SPAWN_FAIL: ` 开头 → true；`LAUNCH_ROOT_UNVERIFIED`（进程可能已起、
/// 只是无法证明归属）→ false。两条独立夹具都经真实 HTTP status 端点断言。
#[tokio::test]
async fn windows_session_create_opencode_shared_retryable_before_launch_only_on_spawn_failure() {
    for (tag, launch_error, expected_retryable) in [
        (
            "spawn-fail",
            "LAUNCH_SPAWN_FAIL: 终端启动失败（C:\\mock\\opencode\\bin\\opencode.exe）：拒绝访问",
            true,
        ),
        (
            "root-unverified",
            "LAUNCH_ROOT_UNVERIFIED: 已拉起 pid 5150 但读不到创建代际，无法证明窗口归属，已终止该进程",
            false,
        ),
    ] {
        let project = TempProject::new(&format!("win-shared-retryable-{tag}"));
        let store = DeviceStore::memory();
        seed_device(&store, DEVICE_ID, "共享新建测试手机");
        seed_policy_off(&store);
        let mut options = found_session(
            ScreenScript::new(Vec::new()),
            LocateScript::always(LocateOutcome::Pending),
        );
        options.launch_error = Some(launch_error.to_string());
        let f = build_fixture(store.clone(), project.path.join("discovery-home"), options);

        let (status, text) = post_create(
            &f,
            DEVICE_ID,
            json!({
                "tool": "opencode",
                "projectPath": project.display(),
                "requestId": format!("req-shared-retryable-{tag}"),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{tag}: {text}");
        let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");

        let task = wait_terminal(&f.state, task_id).await;
        assert_eq!(
            task.phase, "failed",
            "{tag}: 起窗失败必须如实失败：detail={:?}",
            task.detail
        );
        assert_eq!(task.session_id, None, "{tag}: 失败不得携带会话 ID");
        assert_eq!(
            task.retryable_before_launch, expected_retryable,
            "{tag}: 任务态 retryableBeforeLaunch 与错误前缀契约不符：detail={:?}",
            task.detail
        );
        assert_eq!(
            f.launch_requests().len(),
            1,
            "{tag}: 端点受理后必须尝试过一次起窗"
        );
        assert_zero_send_paths(&f);
        assert!(
            f.observer_reads().is_empty(),
            "{tag}: 起窗未成功不得进入观察器前置"
        );

        // 旧客户端缺 requestId 时不能获得可清 pending 的重试许可。
        let (status, text) = status_of(&f, DEVICE_ID, task_id).await;
        assert_eq!(status, StatusCode::OK, "{tag}: {text}");
        assert_eq!(parse_json(&text)["retryableBeforeLaunch"], json!(false), "{tag}: {text}");

        // 原 requestId 同时匹配时才可报告明确的起窗前失败。
        let request = Request::builder()
            .uri(format!("/m/api/v1/session-create/status?taskId={task_id}&requestId=req-shared-retryable-{tag}"))
            .header("cookie", cookie(DEVICE_ID))
            .body(Body::empty()).unwrap();
        let (status, text) = call(&f.app, request).await;
        assert_eq!(status, StatusCode::OK, "{tag}: {text}");
        let view = parse_json(&text);
        assert_eq!(view["phase"], json!("failed"), "{tag}: {text}");
        assert_eq!(view["sessionId"], json!(null), "{tag}: {text}");
        assert_eq!(
            view["retryableBeforeLaunch"],
            json!(expected_retryable),
            "{tag}: status 回执必须只对 LAUNCH_SPAWN_FAIL 前缀放行重试：{text}"
        );
    }
}

/// 建真实 v2 schema（`session_v2` + `session_message`，与 parser 探测口径一致）。
fn create_v2_readback_db(dir: &StdPath) -> PathBuf {
    let path = dir.join("opencode.db");
    let conn = Connection::open(&path).expect("建真实 v2 回读库");
    conn.execute_batch(
        "CREATE TABLE session_v2 (
             id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT,
             time_created INTEGER, time_updated INTEGER, version TEXT
         );
         CREATE TABLE session_message (
             id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
             time_created INTEGER, time_updated INTEGER, data TEXT
         );",
    )
    .expect("建 v2 表");
    path
}

fn insert_v2_session(conn: &Connection, sid: &str, created_ms: i64) {
    conn.execute(
        "INSERT INTO session_v2 (id, project_id, directory, title, time_created, time_updated, version)
         VALUES (?1, 'p1', 'C:\\mock\\proj', 't', ?2, ?2, '2.0.22')",
        rusqlite::params![sid, created_ms],
    )
    .expect("插入 v2 会话行");
}

fn insert_v2_user_message(
    conn: &Connection,
    id: &str,
    sid: &str,
    seq: i64,
    time_ms: i64,
    data: &str,
) {
    conn.execute(
        "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
         VALUES (?1, ?2, 'user', ?3, ?4, ?4, ?5)",
        rusqlite::params![id, sid, seq, time_ms, data],
    )
    .expect("插入 v2 用户消息");
}

/// 真实 SQLite v2 回读夹具：派发边界后的**首条** user 消息是权威首句——
/// 缺正文 / 坏 JSON 时必须返回「未知」，不得跳过它去取第二条正确正文；
/// 同时验证有效首条仍被正常读出（不会被后续消息顶替，也不把边界前旧消息算入）。
#[test]
fn opencode_readback_v2_first_post_submit_user_message_is_authoritative() {
    const SENT_AT_MS: i64 = 1_700_000_500_000;
    const SID_MISSING_TEXT: &str = "ses-readback-first-missing-text";
    const SID_BAD_JSON: &str = "ses-readback-first-bad-json";
    const SID_GOOD: &str = "ses-readback-first-good";
    const CREATED_MS: i64 = SENT_AT_MS - 1_000;

    let tmp = tempfile::tempdir().expect("建临时 v2 库目录");
    let db = create_v2_readback_db(tmp.path());
    {
        let conn = Connection::open(&db).expect("打开 v2 夹具库");
        for sid in [SID_MISSING_TEXT, SID_BAD_JSON, SID_GOOD] {
            insert_v2_session(&conn, sid, CREATED_MS);
        }
        // 缺正文：首条派发后 user 消息没有 data.text，第二条才是正确正文。
        insert_v2_user_message(
            &conn,
            "msg-missing-1",
            SID_MISSING_TEXT,
            1,
            SENT_AT_MS + 10,
            r#"{"time":{"created":1700000500010},"agent":"build"}"#,
        );
        insert_v2_user_message(
            &conn,
            "msg-missing-2",
            SID_MISSING_TEXT,
            2,
            SENT_AT_MS + 20,
            r#"{"text":"第二条正确正文"}"#,
        );
        // 坏 JSON：首条 data 无法解析，第二条才是正确正文。
        insert_v2_user_message(
            &conn,
            "msg-bad-1",
            SID_BAD_JSON,
            1,
            SENT_AT_MS + 10,
            "{not-json",
        );
        insert_v2_user_message(
            &conn,
            "msg-bad-2",
            SID_BAD_JSON,
            2,
            SENT_AT_MS + 20,
            r#"{"text":"第二条正确正文"}"#,
        );
        // 有效首条：必须返回它，而不是后续消息；边界前旧 `hi` 也不得中选。
        insert_v2_user_message(
            &conn,
            "msg-good-0",
            SID_GOOD,
            0,
            SENT_AT_MS - 100,
            r#"{"text":"旧 hi"}"#,
        );
        insert_v2_user_message(
            &conn,
            "msg-good-1",
            SID_GOOD,
            1,
            SENT_AT_MS + 10,
            r#"{"text":"本次首句"}"#,
        );
        insert_v2_user_message(
            &conn,
            "msg-good-2",
            SID_GOOD,
            2,
            SENT_AT_MS + 20,
            r#"{"text":"第二条不应冒充首句"}"#,
        );
    }

    let missing = readback_new_session("opencode", tmp.path(), SID_MISSING_TEXT, SENT_AT_MS)
        .expect("缺正文的首条仍应可读（返回未知正文，不是 Err）")
        .expect("会话行存在必须返回 Some");
    assert_eq!(
        missing.session_created_ms,
        Some(CREATED_MS),
        "创建时刻必须来自 session_v2.time_created"
    );
    assert_eq!(
        missing.first_user_text_after, None,
        "首条缺正文必须保持未知，绝不能用第二条正确正文冒充首句"
    );

    let bad_json = readback_new_session("opencode", tmp.path(), SID_BAD_JSON, SENT_AT_MS)
        .expect("坏 JSON 首条仍应可读（返回未知正文，不是 Err）")
        .expect("会话行存在必须返回 Some");
    assert_eq!(bad_json.session_created_ms, Some(CREATED_MS));
    assert_eq!(
        bad_json.first_user_text_after, None,
        "首条坏 JSON 必须保持未知，绝不能用第二条正确正文冒充首句"
    );

    let good = readback_new_session("opencode", tmp.path(), SID_GOOD, SENT_AT_MS)
        .expect("有效首条应可读")
        .expect("会话行存在必须返回 Some");
    assert_eq!(good.session_created_ms, Some(CREATED_MS));
    assert_eq!(
        good.first_user_text_after.as_deref(),
        Some("本次首句"),
        "有效首条必须被读出，不得被后续消息或边界前旧消息顶替"
    );
}

/// 权威起窗前拒绝（2026-12-09 spec）：**同一设备 + 同一 requestId** 的请求在
/// 起窗之前被明确拒绝（路径校验，未创建任何进程/占位）时，400 必须原样回显
/// `requestId` 并携带 `retryableBeforeLaunch: true`——手机端仅凭「精确回显 + true」
/// 才允许清本机待核对记录。缺回显或 false 一律按普通错误保留记录。
#[tokio::test]
async fn windows_session_create_opencode_prelaunch_reject_echoes_bound_request_with_retry_flag() {
    let project = TempProject::new("win-prelaunch-reject-echo");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));
    // 系统目录黑名单：validate 在 mkdir/起窗之前拒绝，属「明确未启动」。
    let rejected_dir = r"C:\Windows\System32\tuvis-should-not-exist";

    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": rejected_dir,
            "requestId": "req-prelaunch-reject",
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "起窗前路径拒绝应 400：{body}"
    );
    let response = parse_json(&body);
    assert_eq!(response["error"], json!("bad_request"), "{body}");
    assert_eq!(response["reasonCode"], json!("blacklisted"), "{body}");
    assert_eq!(
        response["requestId"],
        json!("req-prelaunch-reject"),
        "400 必须精确回显本次请求 ID，手机端才敢清对应记录：{body}"
    );
    assert_eq!(
        response["retryableBeforeLaunch"],
        json!(true),
        "明确未起窗的权威拒绝必须携带 true：{body}"
    );

    // 零起窗、零占位：拒绝发生在申请窗口之前，不得留下毒化占位。
    assert_eq!(f.launch_requests().len(), 0, "权威拒绝不得起窗");
    assert_eq!(f.strict_texts().len(), 0, "权威拒绝不得发送首句");
    assert_eq!(
        intent_rows(&store, DEVICE_ID, "req-prelaunch-reject"),
        0,
        "权威拒绝不得写窗口占位（后续另建用新 ID，不靠占位兜底）"
    );
    assert!(
        f.state.create_hub.tasks.lock().unwrap().is_empty(),
        "权威拒绝不得占用创建任务簿"
    );
}

/// 旧占位优先于路径校验：同设备 + 同 requestId 已有历史起窗占位（结果未知）时，
/// 即使本次请求带非法路径，也必须以 409 `opencode_window_delivery_unknown` 收口，
/// **不得**携带 `retryableBeforeLaunch: true`——旧请求可能已起窗，本机记录不得被
/// 「新的非法路径」冒充成未启动而清掉。精确回显 + true 只属于「本请求从未起窗」。
#[tokio::test]
async fn windows_session_create_opencode_existing_placeholder_conflicts_without_retry_flag() {
    const REQUEST_ID: &str = "req-existing-placeholder";
    let project = TempProject::new("win-existing-placeholder");
    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    // 旧版本/旧请求留下的窗口占位：无状态行，结果保持未知。
    store.with(|conn| {
        conn.execute(
            "INSERT INTO opencode_native_directory_intents (device_id, request_id, intent_sha256)
             VALUES (?1, ?2, ?3)",
            rusqlite::params![DEVICE_ID, format!("window:{REQUEST_ID}"), &[0_u8; 32][..]],
        )
        .expect("写入旧窗口占位");
    });
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": r"C:\Windows\System32\tuvis-should-not-exist",
            "requestId": REQUEST_ID,
            "firstMessage": "不应触发任何起窗",
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "已有旧占位 + 同 ID 必须以冲突收口，不能被本次路径错误改写成 400：{body}"
    );
    let response = parse_json(&body);
    assert_eq!(
        response["reasonCode"],
        json!("opencode_window_delivery_unknown"),
        "旧占位的结果仍未知：{body}"
    );
    assert_ne!(
        response["retryableBeforeLaunch"],
        json!(true),
        "旧请求可能已起窗，必须不带 true（手机端不得清原记录）：{body}"
    );

    assert_eq!(f.launch_requests().len(), 0, "旧占位拒绝不得起窗");
    assert_eq!(f.strict_texts().len(), 0, "旧占位拒绝不得发送首句");
    assert_eq!(
        intent_rows(&store, DEVICE_ID, REQUEST_ID),
        1,
        "旧占位必须原样保留（不增不减）"
    );
    assert!(
        f.state.create_hub.tasks.lock().unwrap().is_empty(),
        "占位拒绝不得占用创建任务簿"
    );
}

/// D21 正例：合成临时树内「合法但多级缺失」的目标目录必须由服务端一次建齐，
/// 且起窗 cwd 与 locator 作用域都使用同一 canonical 真值；首句仍只发本次根进程。
#[tokio::test]
async fn windows_session_create_opencode_d21_missing_multi_segment_dir_is_created_and_delivered() {
    let project = TempProject::new("win-d21-missing-multi");
    let target = project.path.join("level-1").join("level-2").join("project");
    assert_not_created(&target);
    assert_not_created(&project.path.join("level-1"));

    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, text) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": target.display().to_string(),
            "requestId": "req-d21-missing-multi",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "合法缺多段目标应受理：{text}");
    let task_id = parse_json(&text)["taskId"].as_u64().expect("taskId");
    assert_single_delivery(&f, task_id, "hi").await;

    // 多级缺失全部落盘为目录，且不逃出本次临时项目根。
    assert!(
        std::fs::metadata(&target).expect("目标必须已创建").is_dir(),
        "缺多段目标必须被创建为目录：{}",
        target.display()
    );
    let mut intermediate = project.path.clone();
    for segment in ["level-1", "level-2"] {
        intermediate.push(segment);
        assert!(
            std::fs::metadata(&intermediate)
                .expect("中间目录必须已创建")
                .is_dir(),
            "缺多段路径的中间段必须被创建：{}",
            intermediate.display()
        );
    }
    let project_canon = std::fs::canonicalize(&project.path).expect("项目根 realpath");
    let target_canon = std::fs::canonicalize(&target).expect("目标 realpath");
    assert!(
        target_canon.starts_with(&project_canon),
        "创建落点必须仍在本次临时项目根内：{} vs {}",
        target_canon.display(),
        project_canon.display()
    );

    // 起窗与定位只认同一 canonical 目标，不得回用未规范化串。
    let expected_dir = canonical_request_dir(&target);
    let requests = f.launch_requests();
    assert_eq!(requests.len(), 1, "合法新建必须且只能受控直起一次");
    assert_eq!(
        requests[0].cwd, expected_dir,
        "起窗 cwd 必须是本次新建的 canonical 目标目录"
    );
    let scopes = f.locate_scopes();
    assert!(!scopes.is_empty(), "locator 必须被调用");
    for (_, cwd) in &scopes {
        assert_eq!(cwd, &expected_dir, "locator cwd 必须是同一 canonical 目标");
    }
}

/// D21 负例（文本层禁止）：目标路径命中凭据黑名单时必须**在建目录之前**拒绝，
/// 连半截父目录都不得留下，且零起窗、零严格写、零任务/意向占位。
#[tokio::test]
async fn windows_session_create_opencode_d21_blacklisted_target_creates_no_directory_and_no_window()
{
    let project = TempProject::new("win-d21-blacklisted");
    let forbidden_parent = project.path.join("d21-forbidden");
    let target = forbidden_parent.join(".ssh").join("leaf");
    let request_id = "req-d21-blacklisted";

    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": target.display().to_string(),
            "requestId": request_id,
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "黑名单目标必须 400：{body}"
    );
    assert_prelaunch_reject_response(&body, request_id, "blacklisted");
    assert_not_created(&target);
    assert_not_created(&forbidden_parent);
    assert_prelaunch_rejected_with_zero_side_effects(&f, &store, DEVICE_ID, request_id);
}

/// D21 负例（文本层禁止）：非 ASCII 目标同样在任何落盘之前拒绝——只验证合成
/// 临时树里的缺失父目录未被创建，不接触真实用户目录。
#[tokio::test]
async fn windows_session_create_opencode_d21_non_ascii_target_creates_no_directory_and_no_window() {
    let project = TempProject::new("win-d21-non-ascii");
    let missing_parent = project.path.join("d21-中文项目");
    let target = missing_parent.join("leaf");
    let request_id = "req-d21-non-ascii";

    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": target.display().to_string(),
            "requestId": request_id,
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "非 ASCII 目标必须 400：{body}"
    );
    assert_prelaunch_reject_response(&body, request_id, "non_ascii_path");
    assert_not_created(&target);
    assert_not_created(&missing_parent);
    assert_prelaunch_rejected_with_zero_side_effects(&f, &store, DEVICE_ID, request_id);
}

/// D21 负例（真实目标不可建立）：父路径是普通文件导致 `create_dir_all` 失败时，
/// 只允许返回结构化 `mkdir_failed`，不得留下子目录、不得起窗或写占位。
#[tokio::test]
async fn windows_session_create_opencode_d21_mkdir_failure_creates_no_leaf_and_no_window() {
    let project = TempProject::new("win-d21-mkdir-fail");
    let blocker = project.path.join("blocker.txt");
    std::fs::write(&blocker, b"not a directory").expect("写入阻塞文件");
    let child = blocker.join("child");
    let target = child.join("leaf");
    let request_id = "req-d21-mkdir-fail";

    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": target.display().to_string(),
            "requestId": request_id,
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "建目录失败必须 400：{body}"
    );
    assert_prelaunch_reject_response(&body, request_id, "mkdir_failed");
    assert!(blocker.is_file(), "阻塞文件必须原样保留");
    assert!(!child.exists(), "不得在文件路径下创建子目录");
    assert!(!target.exists(), "不得创建目标叶子目录");
    assert_prelaunch_rejected_with_zero_side_effects(&f, &store, DEVICE_ID, request_id);
}

/// D21 负例（真实目标不可核验）：请求路径位于合成 junction 之下，文本层校验能过，
/// 但 canonical 真值落在黑名单段（`AppData`）。要求**零目录创建**（连 junction
/// 真身里也不得出现叶子目录）且零起窗、零占位。全部夹具位于
/// CARGO_MANIFEST_DIR/target 下的独立临时树，不接触真实用户目录。
#[tokio::test]
async fn windows_session_create_opencode_d21_junction_to_forbidden_real_target_writes_nothing_and_never_launches(
) {
    let project = TempProject::new("win-d21-junction");
    // 合成黑名单真身：仅用于 canonical 复核，不读取任何真实 AppData。
    let real_target = project.path.join("AppData");
    std::fs::create_dir_all(&real_target).expect("建合成真身目录");
    std::fs::write(real_target.join("marker.txt"), b"fixture-only").expect("写入真身标记");
    let link = project.path.join("d21-junction");
    junction::create(&real_target, &link).expect("建合成 junction");
    // 断言中途 panic 也先删掉本次测试自己的 junction，避免 Drop 递归清理跟随链接。
    let _link_guard = JunctionLink(link.clone());
    // 缺失叶子位于 junction 之下：文本校验看不到 AppData 段，真实落点却在其中。
    let target = link.join("leaf");
    let real_leaf = real_target.join("leaf");
    let request_id = "req-d21-junction";

    let entries_before = dir_entry_names(&real_target);
    assert_eq!(entries_before, vec!["marker.txt".to_string()]);

    let store = DeviceStore::memory();
    seed_device(&store, DEVICE_ID, "共享新建测试手机");
    seed_policy_off(&store);
    let f = successful_fixture(store.clone(), project.path.join("discovery-home"));

    let (status, body) = post_create(
        &f,
        DEVICE_ID,
        json!({
            "tool": "opencode",
            "projectPath": target.display().to_string(),
            "requestId": request_id,
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "canonical 真值命中黑名单必须 400：{body}"
    );
    // blacklisted（建目录后复核真值即命中）与 directory_unresolved（改为先解
    // 真实落点、解析不到则不建）都是可接受的诚实拒绝；共同硬要求是零落盘。
    assert_prelaunch_reject_response_any(
        &body,
        request_id,
        &["blacklisted", "directory_unresolved"],
    );
    // 先核窗口侧：当前实现应已做到零起窗/零占位（拒绝发生在起窗前）。
    assert_prelaunch_rejected_with_zero_side_effects(&f, &store, DEVICE_ID, request_id);

    // 再核落盘侧：不可核验的真实目标必须零目录创建（旧「先建后核验」会在
    // junction 真身里留下 leaf，这是本用例要钉住的缺口）。
    assert_not_created(&real_leaf);
    assert_eq!(
        dir_entry_names(&real_target),
        entries_before,
        "不可核验的真实目标不得新增任何目录或文件"
    );
    assert!(
        std::fs::symlink_metadata(&link).is_ok(),
        "测试 junction 必须原样保留（不得删除或跟随清理）"
    );
}

/// 只持有本测试自建的 junction 链接；Drop 只删链接本身，不跟随、不清理真身。
struct JunctionLink(PathBuf);

impl Drop for JunctionLink {
    fn drop(&mut self) {
        let _ = junction::delete(&self.0);
    }
}

/// 目录项名称快照（排序后），用于断言测试夹具未被请求改动。
fn dir_entry_names(dir: &StdPath) -> Vec<String> {
    let mut names = std::fs::read_dir(dir)
        .expect("读取目录项")
        .map(|entry| {
            entry
                .expect("目录项")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}
