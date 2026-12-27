#[cfg(any(target_os = "macos", windows))]
pub use services::antigravity_control::transport::dispatch_supervisor;
#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
pub use services::antigravity_control::transport::shadow_owner;
pub mod adapter;
pub mod candidate_guard;
pub mod commands;
pub mod database;
pub mod errcode;
mod file_identity;
pub mod inject;
pub mod linker;
pub mod monitor;
pub mod plugins;
#[cfg(all(windows, debug_assertions, feature = "agy-r6-windows-flow"))]
pub mod r6_windows_flow;
pub mod remote;
#[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
pub use remote::r6_harness;
/// 只给隔离集成进程提供正常配置、主实例启动和桌面读侧，不开放远程命令。
#[cfg(all(
    feature = "agy-r6-harness",
    debug_assertions,
    any(target_os = "macos", windows)
))]
pub mod r6_install {
    use crate::{
        database::connection::{app_data_home, DB},
        monitor::{hook_listener, hooks},
        services::{antigravity_cli_setup as setup, antigravity_control::config},
    };
    use std::path::Path;

    pub fn checked_root(home: &Path) -> bool {
        #[cfg(target_os = "macos")]
        if dirs::home_dir().as_deref() != Some(home) {
            return false;
        }
        // Windows 的 Known Folder 不随 USERPROFILE 变化。仅本测试实例传入隔离的目录事实。
        #[cfg(windows)]
        if !dirs::home_dir().is_some_and(|system| system != home) {
            return false;
        }
        home.file_name().is_some_and(|s| s == "home")
            && home
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|s| s.to_string_lossy().starts_with("agy-r6-install-"))
            && home == app_data_home()
            && hook_listener::default_events_dir() == home.join(".tuvis/events")
            && std::env::current_dir().is_ok_and(|d| d == home)
            && ["HOME", "TUVIS_HOME", "USERPROFILE", "CFFIXED_USER_HOME"]
                .iter()
                .all(|key| std::env::var_os(key).as_deref() == Some(home.as_os_str()))
            && std::env::var_os("GEMINI_HOME").as_deref() == Some(home.join(".gemini").as_os_str())
    }

    pub fn configure(home: &Path) {
        assert!(checked_root(home));
        assert_eq!(
            DB.lock().unwrap().path().map(Path::new),
            Some(home.join(".tuvis/tuvis.db").as_path())
        );
        let helper = hooks::antigravity_hook_listener_path(home);
        let result = setup::configure_in_with_intent(
            home,
            &helper,
            cfg!(windows),
            |_, _| Err("disabled"),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(result.statusline, "managed");
        assert_ne!(result.statusline_snapshot, "failed");
    }

    pub fn try_configure(home: &Path) -> bool {
        assert!(checked_root(home));
        let helper = hooks::antigravity_hook_listener_path(home);
        let mut committed = false;
        let _ = setup::configure_in_with_intent(
            home,
            &helper,
            cfg!(windows),
            |_, _| Err("disabled"),
            |v| {
                setup::write_takeover_enabled(&DB.lock().unwrap(), v)
                    .map_err(|_| "storage".to_owned())?;
                committed = v;
                Ok(())
            },
        );
        committed
    }

    pub fn try_repair(home: &Path, edit: bool) -> (bool, bool) {
        assert!(checked_root(home));
        let helper = hooks::antigravity_hook_listener_path(home);
        let mut committed = false;
        let out = crate::commands::antigravity::repair_antigravity_cli_config_core(
            home,
            &helper,
            true,
            |_, _| Err("disabled"),
            Path::to_owned,
            config::write_statusline,
            |path, before, written| {
                if edit {
                    std::fs::write(
                        home.join(".gemini/antigravity-cli/settings.json"),
                        br#"{"sharedServer":"attach","statusLine":{"command":"user"}}"#,
                    )
                    .unwrap();
                    return false;
                }
                setup::record_statusline_snapshot(path, before, written)
            },
            |v| {
                setup::write_takeover_enabled(&DB.lock().unwrap(), v)
                    .map_err(|_| "storage".to_owned())?;
                committed = v;
                Ok(())
            },
        );
        (out.is_ok_and(|r| r.repaired), committed)
    }

    #[cfg(target_os = "macos")]
    pub fn facts_epoch(home: &Path) -> Option<u64> {
        assert!(checked_root(home));
        crate::commands::antigravity::install_epoch_for_test().unwrap()
    }

    pub fn wrong_root(home: &Path) {
        assert_eq!(std::env::current_dir().unwrap(), home);
        assert_eq!(app_data_home(), home.join("split"));
        assert!(!home.join("split").exists());
        setup::startup_observer(home);
        assert!(!home.join("split").exists());
    }

    pub fn restore(home: &Path, race: bool) -> bool {
        assert!(checked_root(home));
        let helper = hooks::antigravity_hook_listener_path(home);
        crate::commands::antigravity::restore_antigravity_cli_config_core(
            home,
            &helper,
            || Err("disabled"),
            |_| Err("disabled"),
            |key| {
                let conn = crate::database::connection::DB
                    .lock()
                    .map_err(|_| "storage")?;
                crate::database::dao::settings::try_get_setting_conn(&conn, key)
                    .map_err(|_| "storage")
            },
            |key, raw| {
                DB.lock()
                    .unwrap()
                    .execute("DELETE FROM settings WHERE key=?1 AND value=?2", (key, raw))
                    .unwrap();
                if race {
                    let events = hook_listener::default_events_dir();
                    let mut newer = hook_listener::install_record::load(&events).unwrap();
                    newer.epoch ^= 2;
                    newer.install_id = "replacement".into();
                    hook_listener::install_record::save(&events, &newer).unwrap();
                }
            },
            || Ok(()),
            || Ok(()),
            || {},
        )
        .is_ok_and(|r| r.statusline_outcome == "removed")
    }

    pub fn missing_window(home: &Path, root: &str, born: i64) -> String {
        assert!(checked_root(home));
        format!(
            "{:?}",
            crate::services::antigravity_remote::missing_window_observation(home, root, Some(born))
        )
    }

    pub fn startup(home: &Path) {
        assert!(checked_root(home));
        assert!(crate::database::dao::antigravity_control::start_global(&DB).unwrap());
        setup::startup_observer(home);
    }

    pub fn stage(sid: &str) -> Option<String> {
        assert_eq!(config::control_epoch(), 0);
        crate::commands::antigravity::sid_window_stage(sid)
    }

    pub fn window(home: &Path, born_ms: Option<i64>, completed: bool) -> String {
        format!(
            "{:?}",
            setup::observer_window_state(home, born_ms, completed, true)
        )
    }
}

pub mod services;
pub mod session;
pub mod window;

/// 测试专用工具（临时目录工厂等）：仅测试构建可见，不进发布产物。
#[cfg(test)]
pub(crate) mod test_support;

use tauri::Manager;
#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

/// T4 4.4：W4 本机验收入口（**仅** Windows debug 候选构建编译）。
///
/// 这些命令只存在于候选桌面的 Tauri 命令面；移动 HTTP 路由没有对应入口，手机
/// 无法触达。运行期还要求候选开关、两条批准原线程作用域与桌面本机批准设备
/// 应用进程本次运行的稳定标识（进程内恒定、跨进程重启必变；首调时刻的纳秒时间戳）。
/// 桌宠「物理坠落」按应用重启归位（2026-10-13 用户裁决）：前端启动时拿它比对
/// localStorage 的运行标记，不一致 ⇒ 新一轮运行 ⇒ gravity 重置为关（会话内可再开）。
/// 纯进程内时间戳，不落盘。
#[tauri::command]
fn app_run_id() -> String {
    static RUN_ID: once_cell::sync::Lazy<String> = once_cell::sync::Lazy::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos().to_string())
            .unwrap_or_default()
    });
    RUN_ID.clone()
}

#[tauri::command]
fn update_tray_menu(
    app: tauri::AppHandle,
    show_text: String,
    quit_text: String,
    pet_text: String,
    remote_on_text: String,
    autostart_text: String,
) -> Result<(), String> {
    plugins::system_tray::update_tray_menu(
        &app,
        &show_text,
        &quit_text,
        &pet_text,
        &remote_on_text,
        &autostart_text,
    )
}

/// 托盘菜单统一重建（Task 16）：基础项 + 预设项（带开/关选中态）一次成型。
/// 标签合并语义：传入的标签覆盖持久化值，未传的沿用最近一次值——预设增删/
/// 开关变化处可只追加 presetsLabel 一行调用，无需关心基础项文案。
/// M4 T4 并入：新增 remote_on_text（远程开关项标签，勾选态/地址 Rust 侧自查）。
/// 2026-10-11 并入：autostart_text（开机自启开关项标签，勾选态 Rust 侧实时
/// 自查 autostart 插件状态）；未传沿用持久化值（旧持久化值缺字段按默认补齐）。
/// `update_tray_menu` 保留但前端已不再调用（保留至下个清理窗口移除）
#[tauri::command]
fn refresh_tray(
    app: tauri::AppHandle,
    presets_label: Option<String>,
    show_text: Option<String>,
    pet_text: Option<String>,
    quit_text: Option<String>,
    remote_on_text: Option<String>,
    autostart_text: Option<String>,
) -> Result<(), String> {
    let labels = plugins::system_tray::TrayLabels::merged(
        presets_label,
        show_text,
        pet_text,
        quit_text,
        remote_on_text,
        autostart_text,
    );
    plugins::system_tray::update_tray_with_presets_labeled(&app, &labels)
}

fn open_startup_log(home: &std::path::Path) -> std::io::Result<std::fs::File> {
    let dir = home.join(".tuvis").join("logs");
    std::fs::create_dir_all(&dir)?;
    let log = dir.join("mam.log");
    // 5MB 日志轮转只作用于所选根。
    if std::fs::metadata(&log).is_ok_and(|meta| meta.len() > 5 * 1024 * 1024) {
        let _ = std::fs::rename(&log, dir.join("mam.log.old"));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
}

fn append_startup_panic(path: &std::path::Path, info: impl std::fmt::Display) {
    use std::io::Write;
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(log, "[PANIC] {info}");
    }
}

/// 候选构建的 asset 协议固定拒绝响应（架构裁决 D）。
///
/// 刻意不接收请求 URI：不解析路径、不访问磁盘，也不复用 Tauri 内置 asset
/// 协议的文件读取实现。候选配置虽然启用 `assetProtocol`（满足编译期
/// `protocol-asset` 特性门），运行期一律返回空体 403。
#[allow(dead_code)]
fn candidate_asset_denied_response() -> http::Response<Vec<u8>> {
    http::Response::builder()
        .status(http::StatusCode::FORBIDDEN)
        .body(Vec::new())
        .expect("static 403 response must be constructible")
}

/// 候选 asset 协议处理器：忽略请求内容，固定走拒绝响应。
#[allow(dead_code)]
fn candidate_asset_protocol_response(_request: http::Request<Vec<u8>>) -> http::Response<Vec<u8>> {
    candidate_asset_denied_response()
}

// 构建期写入的候选装配证明：`Some(identifier)` 表示本构建正是该受控候选，
// `None` 表示不是这两个 Windows 候选之一。由 `build.rs` 在读取**本次有效合并
// 配置**（含 `TAURI_CONFIG` overlay）后生成。
//
// 证明只说明「构建时的配置合格」，不能替代运行时对实际 Context 的核对；
// 两者必须同时成立。
include!(concat!(
    env!("OUT_DIR"),
    "/candidate_asset_protocol_proof.rs"
));

/// 候选 asset 协议装配是否满足隔离前提。
///
/// ## 为什么不再读 `assetProtocol.enable`
///
/// `tauri-utils` 的 codegen（`impl ToTokens for AssetProtocolConfig`）只发出
/// `scope`，其余字段走 `..Default::default()`——因此 `generate_context!()` 嵌进
/// 运行时的 `enable` **恒为 `false`**，任何读取它的断言都必然失败。`enable` 的真实
/// 消费者只有构建期的 `Config::features()`（`enable == true` → 要求
/// `protocol-asset` feature），所以它的证明放在 `build.rs`（见
/// `CANDIDATE_ASSET_PROTOCOL_PROOF`）。
///
/// 运行时只核对三件事，缺一即拒：
/// 1. 本构建为该候选生成了证明；
/// 2. 实际交给 builder 的 Context 身份就是该候选；
/// 3. 该 Context 的 scope 恰为字面空数组（`FsScope::AllowedPaths([])`）——
///    对象形式（`{"allow":[]}`）或非空 scope 都不满足隔离前提。
///
/// 不满足时调用方应拒绝启动，而不是回退到内置 asset 处理器。
#[allow(dead_code)]
fn candidate_asset_protocol_is_deny_all(
    proof: Option<&str>,
    expected_identifier: &str,
    config: &tauri::utils::config::Config,
) -> bool {
    proof == Some(expected_identifier)
        && config.identifier == expected_identifier
        && matches!(
            &config.app.security.asset_protocol.scope,
            tauri::utils::config::FsScope::AllowedPaths(paths) if paths.is_empty()
        )
}

// =============================================================================
// M2 Task 5 · Windows Codex Native Dev 专用启动（仅 Windows debug）
// =============================================================================

/// 专用形态的编译期装配事实：只有完整 `windows-codex-native-dev` 才是 NativeDev。
/// 其余构建不签发完整装配 permit，专用启动在这里拒绝，不生成任何可信发送能力。
///
/// `dead_code`：非原生队列族构建只走下面的「已声明失败」桩，本函数在那里不被调用。
#[cfg(all(windows, debug_assertions))]
#[allow(dead_code)]
fn windows_codex_dev_build_assembly() -> remote::windows_codex_dev_runtime::BuildAssembly {
    if cfg!(feature = "windows-codex-native-dev") {
        remote::windows_codex_dev_runtime::BuildAssembly::NativeDev
    } else {
        remote::windows_codex_dev_runtime::BuildAssembly::ScopedWithoutNativeSender
    }
}

/// 运行根必须逐字等于 `%LOCALAPPDATA%\Tuvis\CodexNativeDev\runtime` 的规范化结果。
#[cfg(all(windows, debug_assertions))]
#[allow(dead_code)]
fn windows_codex_dev_root_isolated(
    local_app_data: &std::path::Path,
    runtime_root: &std::path::Path,
) -> bool {
    use remote::windows_codex_dev_runtime as dev;

    let Ok(expected) = dev::runtime_root_for(local_app_data) else {
        return false;
    };
    let (Ok(expected), Ok(actual)) = (
        std::fs::canonicalize(expected),
        std::fs::canonicalize(runtime_root),
    ) else {
        return false;
    };
    expected == actual
}

/// 专用批准文件必须对位专用库：文件来自本机固定根，设备行在专用库中有效且未吊销。
///
/// 返回批准设备 ID（供守卫签发 permit 时携带绑定事实）；任一核验失败 → `None`。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn windows_codex_dev_approval_bound(runtime_root: &std::path::Path) -> Option<String> {
    use remote::windows_codex_dev_runtime as dev;

    // Windows 规范路径带 `\\?\` 前缀；统一成同一份规范根再核对，避免
    // 「同一目录、两种文本」在 DB 绑定检查里误拒。
    let runtime_root = std::fs::canonicalize(runtime_root).ok()?;
    let device_id = dev::approved_device_id_in(&runtime_root).ok()?;
    let db_path = runtime_root
        .join(dev::STATE_DIR_NAME)
        .join(dev::DB_FILE_NAME);
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(db_path, flags).ok()?;
    if !remote::codex_native_queue::conn_store_bound_to_root(&conn, &runtime_root) {
        return None;
    }
    remote::pairing::device_valid(&conn, &device_id, chrono::Utc::now().timestamp_millis())
        .then_some(device_id)
}

/// 正式读者解析并证明批准 A。读者模块只在专用 scope / 既有候选特性下编入；
/// 未编入时明确拒绝，绝不把「未装配」当成可发送。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn windows_codex_dev_resolve_locator(
    runtime_root: &std::path::Path,
    home: &std::path::Path,
    thread_id: &str,
) -> Result<std::sync::Arc<remote::codex_native_queue_identity::NativeQueueAppThreadLocator>, String>
{
    // 原始 `~/.codex` 文本由守卫认可后传入，父端不从 HTTP / SQLite / argv 换根。
    let raw_codex_home = home.join(".codex");
    // 专用 dev 路径也必须先登记本次启动认可的范围：否则 reader 子进程拿不到
    // APPROVED_* 私有环境白名单，按 fail-closed 直接拒绝（不得从请求帧反推授权）。
    // data_root 用守卫认可的隔离运行根，与下面 resolve_via_reader 的入参逐字一致。
    let startup = remote::codex_native_queue_identity::startup_scope_for_approved_paths(
        thread_id,
        runtime_root,
        &raw_codex_home,
    )
    .map_err(|error| error.reason_code().to_owned())?;
    remote::codex_native_queue_identity::set_startup_scope(startup);
    remote::codex_native_queue_identity::NativeQueueAppThreadLocator::resolve_via_reader(
        runtime_root,
        &raw_codex_home,
        thread_id,
    )
    .map(std::sync::Arc::new)
    .map_err(|error| error.reason_code().to_owned())
}

/// 专用入口（**原生队列族构建**）：返回 `true` 表示本次进程已被专用形态接管，
/// 调用方必须立即返回，绝不 fallthrough 到普通建库、监听恢复、scan 或 Tauri
/// 托盘/后台任务。
///
/// 本函数引用 `codex_native_queue_identity`（正式读者/定位器），因此必须与原生
/// 队列族使用**同一编译谓词 P**；未编入该族的构建走下面的「已声明失败」桩。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        test
    )
))]
fn run_windows_codex_native_dev(context: &tauri::Context<tauri::Wry>) -> bool {
    use remote::windows_codex_dev_runtime as dev;

    let identifier = context.config().identifier.as_str();
    // M1 / 旧 Mac 候选有各自的启动守卫；M2 profile 不得越过它们的分流，
    // 否则一个已声明但损坏的 M2 profile 会阻断旧候选。
    if identifier == candidate_guard::WINDOWS_NATIVE_QUEUE_IDENTIFIER
        || identifier == candidate_guard::CANDIDATE_IDENTIFIER
    {
        return false;
    }
    let dedicated = identifier == candidate_guard::WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER;
    let resolved = match dev::profile_state_from_system() {
        Ok(state) => state,
        // 普通 Windows dev 仍允许「本机根本没有 LOCALAPPDATA」沿用旧行为；
        // 专用 identifier 下同条件属于已请求的失败，必须由显式入口自检拦住。
        Err(dev::ProfileError::LocalAppDataUnavailable) if !dedicated => return false,
        Err(error) => candidate_guard::exit_as_candidate(&error.to_string()),
    };
    // 显式 identifier 只接受 Declared；普通 identifier 遇到 Declared 也必须拒绝，
    // 避免带有效 profile 却以普通 identifier 启动成公网实例。
    let plan = if dedicated {
        dev::plan_explicit_entry(Ok(resolved.clone()))
    } else {
        dev::plan_default_entry(Ok(resolved.clone()))
    }
    .unwrap_or_else(|error| candidate_guard::exit_as_candidate(&error.to_string()));
    if plan == dev::DevLaunchPlan::NormalDev {
        return false;
    }
    if !dedicated {
        candidate_guard::exit_as_candidate("windows_codex_native_dev_identifier_mismatch");
    }
    let profile = resolved
        .profile()
        .expect("Declared 状态必带 profile")
        .clone();
    let local_app_data = dev::local_app_data_from(std::env::var_os("LOCALAPPDATA").as_deref())
        .unwrap_or_else(|error| candidate_guard::exit_as_candidate(&error.to_string()));
    let runtime_root = dev::runtime_root_for(&local_app_data)
        .unwrap_or_else(|error| candidate_guard::exit_as_candidate(&error.to_string()));
    let assembly = windows_codex_dev_build_assembly();

    // 守卫先核 identifier/环境/独占根/**profile.listenIp:19431 绑定**，再调用本
    // 范围内前置检查（批准 + R6 正式读者），返回绑定事实；任一项失败都释放预留
    // listener，绝不落回普通入口。
    let home = dirs::home_dir().unwrap_or_else(|| {
        candidate_guard::exit_as_candidate("windows_codex_native_dev_home_unknown")
    });
    let thread_id = profile.thread_id.clone();
    let listen_ip = profile.listen_ip;
    // 正式读者在守卫范围内前置检查内完成（Resolve + VerifyBoundA）；定位器经
    // 本局部变量交回，不写全局单例、不重新解析。
    let mut preflight_locator: Option<
        std::sync::Arc<remote::codex_native_queue_identity::NativeQueueAppThreadLocator>,
    > = None;
    let mut startup = candidate_guard::verify_windows_codex_native_dev_startup_with_ip(
        identifier,
        dirs::home_dir,
        || {
            if assembly != dev::BuildAssembly::NativeDev {
                return Err("codex_native_dev_build_not_assembled");
            }
            if !windows_codex_dev_root_isolated(&local_app_data, &runtime_root) {
                return Err("codex_native_dev_root_not_isolated");
            }
            let Some(approved_device_id) = windows_codex_dev_approval_bound(&runtime_root) else {
                return Err("codex_native_dev_approval_missing");
            };
            // 正式读者：ResolveApprovedA + VerifyBoundA 都在受控阻塞边界内同步完成，
            // 任一失败即拒绝（不得把「未装配/超时」当成可发送）。
            let locator = windows_codex_dev_resolve_locator(&runtime_root, &home, &thread_id)
                .map_err(|error| {
                    log::error!("codex_native_dev_reader_resolve_failed: {error}");
                    // 专用启动是受控诊断形态：把真实 reason 打到 stderr，
                    // 否则启动失败只剩一个固定串，无法定位是哪个 reader 阶段拒绝。
                    eprintln!("CODEX_NATIVE_DEV_READER_RESOLVE_FAILED={error}");
                    "codex_native_dev_reader_not_verified"
                })?;
            let reader_client = remote::codex_native_queue_identity::capture_reader_port()
                .ok_or("codex_native_dev_reader_port_unavailable")?;
            locator
                .verify_via_reader_with(&reader_client)
                .map_err(|error| {
                    let reason = error.locator_error().reason_code();
                    log::error!("codex_native_dev_reader_verify_failed: {reason}");
                    eprintln!("CODEX_NATIVE_DEV_READER_VERIFY_FAILED={reason}");
                    "codex_native_dev_reader_not_verified"
                })?;
            preflight_locator = Some(locator);
            Ok(candidate_guard::ScopedDevPreflightFacts {
                approved_device_id,
                approved_thread_id: thread_id.clone(),
                reader_resolve_verified: true,
                reader_verify_bound_verified: true,
            })
        },
        listen_ip,
        std::env::args_os().nth(1).is_some(),
    )
    .unwrap_or_else(|error| candidate_guard::exit_as_candidate(error))
    .unwrap_or_else(|| candidate_guard::exit_as_candidate("windows_codex_native_dev_not_selected"));

    let proven_root = startup.root.clone();
    if !windows_codex_dev_root_isolated(&local_app_data, &proven_root) {
        candidate_guard::exit_as_candidate("codex_native_dev_root_not_isolated");
    }
    // 正式读者已在范围内前置检查里完成 Resolve + VerifyBoundA；这里只取回同一份
    // 定位器（不重新解析、不再开库）。
    let locator = preflight_locator.take().unwrap_or_else(|| {
        candidate_guard::exit_as_candidate("codex_native_dev_reader_not_verified")
    });
    // 所有运行层事实均已逐项证明后再走统一核验，第一拒绝层保持固定顺序。
    // 检查项来自**本链实际完成的门**（每一门失败都已在上方 exit，走到这里即已证）：
    // 装配、隔离根、批准（读库成功）、端口（已预约且地址断言通过）、正式读者。
    let checks = dev::DeclaredProfileChecks {
        build_assembled: dev::CheckOutcome::Proven,
        runtime_root_isolated: dev::CheckOutcome::Proven,
        device_approval_bound: dev::CheckOutcome::Proven,
        listener_addr_verified: dev::CheckOutcome::Proven,
        reader_verified: dev::CheckOutcome::Proven,
    };
    if let Err(error) =
        dev::verify_declared_profile(&profile, &dev::SystemLocalIpv4Ownership, &checks)
    {
        candidate_guard::exit_as_candidate(&error.to_string());
    }

    // 预留 listener 先取出（随后 `startup.permit` 会被移动进策略；不能半边移动）。
    let listener = startup
        .take_listener()
        .unwrap_or_else(|| candidate_guard::exit_as_candidate("codex_native_dev_listener_missing"));
    let policy = dev::ScopedDevPolicy::new(startup.permit.clone(), &local_app_data, profile)
        .unwrap_or_else(|error| candidate_guard::exit_as_candidate(&error.to_string()));
    // 就绪断言（缺口 1）：预留 listener 的实际地址必须逐字等于
    // `profile.listenIp:19431`；不匹配即拒绝，绝不发布 ready。
    let expected_addr = policy.listen_addr();
    let actual_addr = listener.local_addr().unwrap_or_else(|error| {
        candidate_guard::exit_as_candidate(&format!(
            "codex_native_dev_listener_addr_unverified:{error}"
        ))
    });
    if let Err(error) = dev::ensure_bound_listen_addr(actual_addr, policy.profile().listen_ip) {
        candidate_guard::exit_as_candidate(&error.to_string());
    }
    if actual_addr != expected_addr {
        candidate_guard::exit_as_candidate("codex_native_dev_listener_addr_mismatch");
    }
    // `assemble_scoped_dev_services` 把预留的 std listener 转成 tokio listener，
    // 必须在 Tokio runtime 上下文内完成（与既有 M1 bind/listener 装配同纪律）。
    let services = tauri::async_runtime::block_on(async {
        remote::server::assemble_scoped_dev_services(&policy, locator, listener)
    })
    .unwrap_or_else(|error| candidate_guard::exit_as_candidate(&error));
    let runtime = std::sync::Arc::new(dev::WindowsCodexDevRuntime::assemble(
        policy,
        services,
        app_run_id(),
    ));

    // 专用 context 只用于专用 Tauri 外壳；asset 协议固定 403，不读任何本地文件。
    let dedicated_context = app_tauri_context();
    if !candidate_asset_protocol_is_deny_all(
        CANDIDATE_ASSET_PROTOCOL_PROOF,
        candidate_guard::WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER,
        dedicated_context.config(),
    ) {
        candidate_guard::exit_as_candidate(
            "windows_codex_native_dev_asset_protocol_must_be_enabled_with_empty_scope",
        );
    }
    let runtime_for_setup = runtime.clone();
    let builder = tauri::Builder::default()
        .register_uri_scheme_protocol("asset", |_context, request| {
            candidate_asset_protocol_response(request)
        })
        .setup(move |app| {
            app.manage(runtime_for_setup.clone());
            let served = tauri::async_runtime::block_on(async move {
                dev::serve_windows_codex_native_dev_listener(runtime_for_setup).await
            });
            if let Err(error) = served {
                candidate_guard::exit_as_candidate(error.code());
            }
            // 就绪断言：实际监听地址必须逐字等于 profile.listenIp:19431。
            // 恢复失败时 serve_listener 不会执行（且状态槽被清空），这里必然不等。
            let expected = dev::listen_addr_for(listen_ip);
            if remote::server::windows_codex_native_dev_listening_addr() != Some(expected) {
                candidate_guard::exit_as_candidate("codex_native_dev_listener_not_live");
            }
            Ok(())
        });
    let app = builder
        .build(dedicated_context)
        .expect("error while building windows codex native dev application");
    app.run(move |_app, event| {
        // 持有 lease 直到进程退出；专用形态不运行普通退出清理/隧道关闭。
        let _startup_lease = &startup;
        if matches!(event, tauri::RunEvent::Exit) {
            // 普通 cleanup 会触碰日用资源与隧道，专用形态刻意不执行。
        }
    });
    true
}

/// **成对 cfg 桩**：未编入原生队列族（谓词 P 为假）的构建里，专用入口不可能
/// 成立——本构建没有正式读者/原生发送器，专用 profile 即使声明也只能是「已声明
/// 的失败」，绝不能降级成普通公网实例。这里返回 `false`（未接管）且**不改变**
/// 普通 dev 的任何行为；真实形态核验由启动器/`dev-preflight` 在入口侧拒绝。
#[cfg(all(windows, debug_assertions))]
#[cfg(not(any(
    feature = "native-queue-phase1-candidate",
    feature = "native-queue-reader-tests",
    feature = "native-queue-e2e",
    feature = "windows-codex-dev-scope",
    test
)))]
fn run_windows_codex_native_dev(context: &tauri::Context<tauri::Wry>) -> bool {
    // 专用 identifier 但本构建没有原生队列族（无正式读者/原生发送器）：
    // 这是「已声明的失败」，**不得**静默降级成普通公网实例（那会让一个声明了
    // 专用运行的构建以普通 dev 形态监听 9420 并沿用日用配对库）。
    if context.config().identifier == candidate_guard::WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER {
        candidate_guard::exit_as_candidate("codex_native_dev_build_not_assembled");
    }
    false
}

fn app_tauri_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 候选隔离启动守卫（2026-11-13 裁决）：先取 Tauri Context 识别 identifier，
    // 候选构建在任何日志/数据库/资源/Hook/桥接/远程恢复**之前**核验隔离启动条件；
    // 不满足 → 「请通过候选启动脚本打开」并立即退出。真实构建 identifier 不同，
    // 本分支恒跳过（行为零变化）。
    let context = app_tauri_context();
    // =============================================================================
    // M2 Task 5 · Windows Codex Native Dev **专用启动分支**
    // =============================================================================
    // 位置纪律：在**任何日志、普通建库、监听恢复、scan 或 Tauri 副作用之前**走本
    // 分支，**避免 fallthrough**——专用形态**不**落回普通模式（那会把「已声明的
    // 专用」悄悄降级成普通公网实例）。
    //
    // 本分支**不**做的事：
    // * 不 `remote::STATE.clone()`（专用实例持有独立 Store 与 A 源）；
    // * 不翻转 `candidate_enabled()`（普通路径行为零变化）；
    // * 不写 `codex_native_queue_identity` 的全局单例（M2 不在 `establish` 写全局
    //   ——A 由**专用上下文**持有）；
    // * 不挂普通托盘写控制、不启用普通后台恢复、不启动通用 scan_bus。
    #[cfg(all(windows, debug_assertions))]
    if run_windows_codex_native_dev(&context) {
        // 专用形态已接管本次进程：正常返回即结束 run()（**不**继续普通启动链）。
        return;
    }
    // 原生队列第一阶段候选（T4）：把隔离启动守卫放在**任何日志/建库/扫描/监听
    // 之前**。只有 `native-queue-phase1-candidate` 证据构建编译本分支；普通构建
    // 与 UIA 候选不编入，行为逐字不变。守卫失败按受控启动错误退出（stderr +
    // 立即退出），绝不落回普通模式或沿用日用数据根。成功后保留句柄（实例互斥 +
    // 已预留的 19430 监听）直到进程结束，并在启动服务时交付该监听。
    #[cfg(all(windows, feature = "native-queue-phase1-candidate"))]
    let native_queue_startup = candidate_guard::verify_windows_native_queue_startup(
        &context.config().identifier,
        dirs::home_dir,
        || Ok(()),
    )
    .unwrap_or_else(|error| candidate_guard::exit_as_candidate(error));
    #[cfg(all(windows, feature = "native-queue-phase1-candidate"))]
    if native_queue_startup.is_some() {
        let scope = remote::codex_native_queue::candidate_scope()
            .unwrap_or_else(|_| candidate_guard::exit_as_candidate("nq_scope_invalid"));
        // Task 1 · 步骤 3：走**真实读者子进程**（`ResolveApprovedA`）解析并证明
        // 批准线程 A，父端只拿到期望定位描述（路径 + FileId + 来源 + 首行对位）。
        //
        // 启动范围（隔离资料根 + **原始**默认 `.codex` 根）只来自启动 guard
        // 认可的启动范围：**不**从 HTTP / SQLite 记录 / argv 用户参数 / PATH 取得。
        // 父端 canonicalize 会吞掉「原始根路径」检查，所以这里传**原始**文本
        // （`home.join(".codex")`），由 reader 侧逐字 + 归一双重核对。
        let home = dirs::home_dir().unwrap_or_else(|| {
            candidate_guard::exit_as_candidate("nq_codex_home_override_forbidden")
        });
        let raw_codex_home = home.join(".codex");
        let data_root = remote::codex_native_queue::candidate_data_root_isolated()
            .unwrap_or_else(|code| candidate_guard::exit_as_candidate(code));
        // 严格无损 UTF-8：原始根任一不可无损表示即拒，绝不用 to_string_lossy
        // 把替换字符写进授权范围（R6 §3）。
        let startup = remote::codex_native_queue_identity::startup_scope_for_approved_paths(
            &scope.thread_id,
            &data_root,
            &raw_codex_home,
        )
        .unwrap_or_else(|error| candidate_guard::exit_as_candidate(error.reason_code()));
        // 登记本次启动认可的范围：后续每次读者调用都把它放进本次子进程的
        // 私有环境白名单，reader 在**首个文件打开前**对位请求的 A/roots。
        remote::codex_native_queue_identity::set_startup_scope(startup);
        let locator =
            remote::codex_native_queue_identity::NativeQueueAppThreadLocator::resolve_via_reader(
                &data_root,
                &raw_codex_home,
                &scope.thread_id,
            )
            .unwrap_or_else(|e| candidate_guard::exit_as_candidate(e.reason_code()));
        // 只有**干净结果**才建立运行态；启动拒绝**不退普通模式**（按启动错误退出）。
        let permit = candidate_guard::NativeQueueStartupPermit::issue_from_guard();
        remote::codex_native_queue_identity::establish(
            permit,
            remote::codex_native_queue_identity::NativeQueueRuntime {
                locator,
                test_only: false,
            },
        )
        .unwrap_or_else(|e| candidate_guard::exit_as_candidate(e));
    }
    #[cfg(all(windows, feature = "native-queue-phase1-candidate"))]
    let native_queue_root = native_queue_startup
        .as_ref()
        .map(|startup| startup.root.clone());
    #[cfg(not(all(windows, feature = "native-queue-phase1-candidate")))]
    let native_queue_root: Option<std::path::PathBuf> = None;
    let native_queue_candidate = native_queue_root.is_some();
    let isolated_candidate = native_queue_candidate;
    let candidate_isolated_root = native_queue_root.clone();
    #[cfg(all(windows, feature = "native-queue-phase1-candidate"))]
    let mut native_queue_listener = if native_queue_candidate {
        Some(
            tauri::async_runtime::block_on(
                crate::remote::server::bind_windows_native_queue_candidate_listener(),
            )
            .unwrap_or_else(|error| candidate_guard::exit_as_candidate(&error)),
        )
    } else {
        None
    };
    let candidate_policy = if context.config().identifier == candidate_guard::CANDIDATE_IDENTIFIER {
        if !cfg!(debug_assertions) {
            candidate_guard::exit_as_candidate(
                "候选构建仅支持 debug 模式，禁止以 release 形态启动",
            );
        }
        remote::candidate_read_scope::mark_candidate_build();
        let env = candidate_guard::CandidateStartupEnv::from_process_env();
        if let Err(error) =
            candidate_guard::verify_candidate_startup(&env, std::env::current_exe().ok())
        {
            candidate_guard::exit_as_candidate(&error);
        }
        // 启动核验通过后立即固定 CandidatePolicy（含批准根与项目目录的 dev/ino），
        // 避免延迟到首次 /file 读取才固定而被启动后替换的目录绕过。
        Some(remote::candidate_read_scope::policy())
    } else {
        None
    };
    // 日志**写文件**而非 stderr（2026-10-03 终端污染事故）：debug exe 以分离方式
    // 启动时没有自己的控制台，AttachConsole 读屏/注入期间其它线程的 stderr 写入
    // 会落进**被附加的外部终端**（活体实证：claude TUI 表单行被 兔维斯 WARN 日志
    // 覆盖 → 屏读解析失败 → 自由作答中止）。写 ~/.tuvis/logs/mam.log 彻底杜绝，
    // 且日志可回查。文件打不开（权限等）→ 回落 stderr（旧行为）。
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    let log_home = candidate_isolated_root.or_else(dirs::home_dir);
    let opened = log_home.as_deref().and_then(|h| open_startup_log(h).ok());
    let logger_init = match opened {
        Some(file) => builder
            .target(env_logger::Target::Pipe(Box::new(file)))
            .try_init(),
        None if native_queue_candidate => {
            candidate_guard::exit_as_candidate("windows_native_queue_candidate_log_open_failed")
        }
        None => builder.try_init(), // 日用保留 stderr 回落。
    };
    if native_queue_candidate && logger_init.is_err() {
        candidate_guard::exit_as_candidate("windows_native_queue_candidate_log_init_failed");
    }
    if let Some(error) = remote::candidate_read_scope::fixed_invalid_error(candidate_policy) {
        log::error!("候选读取范围配置非法，读链按全拒策略运行: {error}");
    }
    // **panic 消息也写日志文件**（评审 M3）：默认 panic hook 写 stderr，AttachConsole
    // 竞态下同样会污染外部终端。包一层：先落文件再交还原 hook。
    let panic_target = log_home.map(|h| h.join(".tuvis").join("logs").join("mam.log"));
    // 默认 hook 在**非 panicking 时**先取下保存——hook 内调用 take_hook 在新版
    // Rust 会 panic（cannot modify the panic hook from a panicking thread），
    // 递归 panic 直接 abort 且吞掉真实错误（12:47 启动实录）
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(path) = &panic_target {
            append_startup_panic(path, info);
        }
        default_hook(info);
    }));
    database::init();

    // =============================================================================
    // 普通 Windows dev · 原生文本发送运行许可装配（P0-7）
    // =============================================================================
    // 位置纪律：**必须在所有候选/专用守卫判完之后**（此处），且满足**三项同时成立**
    // 才从实际 Store 装配：
    //   ① 编译期：编入了**普通入口**特性（`windows-codex-ordinary-native-dev`）——
    //      单凭 `windows-codex-native-core` 只编能力，**不授予**运行许可；
    //   ② identifier 是普通 Windows 实例（不是 M1/UIA/Mac 候选、不是专用 dev）；
    //   ③ 候选互斥已判完：M1 与 UIA 候选都未接管本次进程（会提前 return/exit）。
    // 错误候选先拒绝，**不**在判定前触碰惰性 DB（那会先迁移/建库）。
    #[cfg(all(any(windows, target_os = "macos"), feature = "codex-ordinary-native"))]
    {
        let identifier = context.config().identifier.as_str();
        // 资格判定是**纯函数**（不碰 DB）；不成立就直接跳过，绝不先访问惰性库。
        // 生产路径固定走 `startup_install_if_eligible`：它先判定、后访问 Store，
        // 与启动矩阵测试断言的是**同一个**入口。
        // 记录装配结果（不再 `let _ =` 丢弃）：装配失败必须能在启动日志里查到，
        // 否则「运行态没起来」只能靠后续请求 503 反推。
        let installed = remote::ordinary_dev_native_send::startup_install_if_eligible(
            cfg!(feature = "codex-ordinary-native"),
            identifier,
            isolated_candidate,
        );
        log::info!(
            "普通原生队列装配结果: installed={} touched_store={}",
            installed.installed,
            installed.touched_store
        );
    }
    // Windows 候选不自动导入日用资源、补链或向真实工具注册 Hook。
    if !isolated_candidate {
        monitor::hooks::register_all_hooks();
    }

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_focus();
                let _ = window.unminimize();
                let _ = window.show();
            }
        }))
        .setup(move |app| {
            if !isolated_candidate {
                // J01：仅在获得单实例主实例资格后（.setup() 内）才允许同步执行仓库事务恢复，
                // 完成后再派发后台维护，防止次实例在准入前误回滚主实例正在提交的包。
                match database::dao::antigravity_control::start_global(&database::connection::DB) {
                    Ok(true) => (),
                    Ok(false) => log::warn!("Antigravity 控制恢复失败，已隔离待恢复记录"),
                    Err(_) => log::warn!("Antigravity 控制恢复屏障未确认，本次启动保持关闭"),
                }
                if let Some(home) = dirs::home_dir() {
                    services::antigravity_cli_setup::startup_observer(&home);
                }
                dispatch_startup_if_primary(true, &database::connection::DB, |repo_recovery_ok| {
                    std::thread::spawn(move || {
                        run_startup_background_maintenance(repo_recovery_ok);
                    });
                });
            }
            // 开机自启静默面（2026-10-11）：自启注册项带 --tuvis-autostart 识别参数，
            // 检测到 → 主窗口不弹（托盘常驻，需要时从托盘点开）。手动启动无此参数，
            // 永远正常显窗；桌宠不受影响（按其自身开关照常出现）。窗口虽以
            // visible:true 静态创建，但 setup 先于事件循环首轮绘制，此处 hide 不闪窗
            let argv: Vec<String> = std::env::args().collect();
            if commands::autostart::is_autostart_launch(&argv) {
                log::info!("开机自启启动：主窗口静默（托盘常驻）");
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }
            // 在 dev 模式下自动打开 devtools，启用 CDP 远程调试。
            // F0 探针要求 Tuvis 保持真后台：devtools 是独立可见窗口，会抢焦点，
            // 只有 Windows debug 的 F0 探针环境会跳过，macOS 不消费该变量。
            #[cfg(debug_assertions)]
            if !isolated_candidate
                && candidate_guard::should_open_debug_devtools(cfg!(windows), false)
            {
                if let Some(window) = app.get_webview_window("main") {
                    window.open_devtools();
                }
            }
            // macOS AX 通道：可选地在启动时**主动请求**辅助功能权限。
            //
            // 为什么需要这条：本机 macOS 的「隐私与安全性」面板不列「辅助功能」，
            // 无法手动把裸二进制加进去；只有 App 自己调用带 prompt 的
            // `AXIsProcessTrustedWithOptions`，系统才会弹出授权对话框并把本进程
            // 加进 TCC 列表。
            //
            // 只在 `TUVIS_CODEX_AX_REQUEST_TRUST=1` 时触发——正常启动不弹任何对话框。
            #[cfg(all(target_os = "macos", debug_assertions))]
            if std::env::var("TUVIS_CODEX_AX_REQUEST_TRUST").as_deref() == Ok("1") {
                crate::services::codex_desktop_ax_bindings::request_trust_with_prompt();
            }
            // 桌宠窗口：延迟创建（spec §4.1）。不能在 setup 里立即建——Windows 上主窗口
            // WebView2 控制器初始化期存在竞态，立即创建会偶发 E_INVALIDARG 且被
            // tauri 吞错成幽灵窗口（详见 commands/pet.rs 模块注释）；延迟 800ms 避开
            if !isolated_candidate {
                let pet_handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    if let Err(e) = commands::pet::create_pet_window(&pet_handle) {
                        log::warn!("pet window create failed: {}", e);
                    }
                });
            }
            // M4：全局句柄落位（先于 restore_on_launch——隧道自启即可发通知）
            let _ = crate::remote::events::APP_HANDLE.set(app.handle().clone());
            // 会话扫描总线必须早于远控 listener 恢复：首个远程读取即使撞上首扫，
            // 也会等待成功快照，而不会把初始化中的 degraded 空结果当成真实空列表。
            // Task 1：NQ 生产候选在启动通用扫描之前完成分流——已建立运行态即只读取
            // 获准线程 A 的专用源，绝不启动通用历史扫描（B / 其它工具历史零打开）。
            // 普通实例、Mac AX 与 UIA 候选逐字保留原启动顺序与行为。
            #[cfg(all(
                windows,
                debug_assertions,
                any(
                    feature = "native-queue-phase1-candidate",
                    feature = "native-queue-reader-tests",
                    feature = "native-queue-e2e",
                    feature = "windows-codex-dev-scope",
                    test
                )
            ))]
            if crate::remote::codex_native_queue_identity::established().is_some() {
                log::info!("native_queue_a_only_session_source: 已跳过通用 scan_bus");
            } else {
                crate::adapter::scan_bus::start(app.handle().clone());
            }
            #[cfg(not(all(
                windows,
                debug_assertions,
                any(
                    feature = "native-queue-phase1-candidate",
                    feature = "native-queue-reader-tests",
                    feature = "native-queue-e2e",
                    feature = "windows-codex-dev-scope",
                    test
                )
            )))]
            crate::adapter::scan_bus::start(app.handle().clone());
            #[cfg(all(windows, feature = "native-queue-phase1-candidate"))]
            if native_queue_candidate {
                app.manage(tauri::async_runtime::block_on(async {
                    crate::remote::install_zcode_hub()
                }));
                let _ = crate::remote::ensure_pin_auto();
                let listener = native_queue_listener
                    .take()
                    .expect("candidate listener was reserved before initialization");
                if let Err(error) = tauri::async_runtime::block_on(async move {
                    crate::remote::server::serve_windows_native_queue_candidate_listener(listener)
                }) {
                    log::error!("windows_native_queue_candidate_listener_failed: {error}");
                    candidate_guard::exit_as_candidate(&error);
                }
                if crate::remote::server::windows_native_queue_candidate_listening_port()
                    != candidate_guard::windows_native_queue_candidate_port()
                {
                    candidate_guard::exit_as_candidate(
                        "windows_native_queue_candidate_listener_not_live",
                    );
                }
                return Ok(());
            }
            // R1（OpenCode 看板窗口观察）：异步采集 TUI 只读插件的路由读数入快照缓存
            // （monitor::opencode_observation），find_sessions 同步消费——失败静默降级
            // 为无观察，不影响扫描主链路
            crate::monitor::opencode_observation::spawn_runtime();
            // 尽早启动事件监控；首拍会额外做一次 Event 对账，覆盖冷扫读取事件之后、
            // wakeup 基线落位之前的写入，且不被远控恢复等后续启动工作延后。
            crate::adapter::wakeup::spawn_runtime();
            // T5（2A 改操作卡）：codex 信任门常驻操作卡——register_all_hooks 在
            // run() 早期执行（彼时 builder 未构建、AppHandle 不可得）只置 pending
            // KV，此处句柄就绪后消费：pending 且未销账（shown）才弹；销账只发生在
            // 用户点「复制命令」/「不再提醒」（codex_trust_notice_ack 命令）
            monitor::hooks::consume_codex_trust_notice(app.handle());
            // H04（审查 I4①）：安装 DSH 卡片实例归属器（monitor 扫描从此给已核验
            // 实例的卡片写 dshInstanceId；多义/未核验 → None 不猜）。失败不影响启动。
            services::dsh_control::production::install_instance_attributor();
            // T09 启动恢复门（必须在远程服务开放**之前**）：先把崩溃遗留的
            // `reserved` 动作恢复为 `unknown_delivery`（不自动重投），成功才放行
            // DSH 写入口；失败则关闭写入口并继续启动（读路径仍可服务、远控卡显示
            // 不可写）。这样远程服务开放时不存在「恢复窗口」——新请求要么看到
            // 已恢复状态，要么被写门显式拒绝（DSH_ACTION_WRITE_GATED）。
            match services::dsh_control::production_hub().startup_recovery() {
                Ok(0) => {}
                Ok(n) => log::info!(
                    "dsh action ledger: recovered {n} reserved action(s) to unknown_delivery"
                ),
                Err(e) => log::warn!(
                    "dsh action ledger recovery failed; DSH write entry stays closed: {}: {}",
                    e.code,
                    e.detail
                ),
            }
            // B2/P1-D（T10 复审）：恢复完成后全量推进排队消息——崩溃前从未发送的
            // queued 逐条送出（在途残留已被恢复收口为 unknown_delivery，不自动重
            // 投）。**P1-D**：先等本代凭据就绪（插件经本机 IPC 交付 cookie 的节奏
            // 与应用启动异步）——就绪前推进会把排队消息误标 Failed；上限 120 秒，
            // 超时即放行（泵内部每轮预检就绪，仍不可用 → 保留 Queued 等下一次
            // 触发：效果/派发/重启）。
            tauri::async_runtime::spawn(async move {
                let hub = services::dsh_control::production_hub();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
                while !hub.native_ready().await && std::time::Instant::now() < deadline {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                hub.advance_all_queues().await;
            });
            // P1-B 收刈循环：效果源超期未确认的 accepted 动作 → unknown_delivery
            //（不自动重投），随后全量推进被释放会话的排队。60s 一扫（预算 15 分钟）。
            tauri::async_runtime::spawn(async move {
                let hub = services::dsh_control::production_hub();
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    hub.reap_unconfirmed_effects().await;
                }
            });
            // T7.1 C2b：进程内唯一 ZCode 控制 Hub——Tauri managed state（桌面 IPC）
            // 与远程 STATE（/m/api/v1）共用同一 Arc（无第二 Hub、无第二 relay）。
            // `ZcodeHub::new` 必须在 Tokio runtime 内构造（relay 事件泵/桥 actor）；
            // 构造零授权、零连接、零浏览器：状态按保存链接 = needs_config/needs_auth。
            let zcode_hub =
                tauri::async_runtime::block_on(async { crate::remote::install_zcode_hub() });
            // 桌面 IPC 与远程 STATE 共用同一 Arc（manage 只克隆，原个留给启动任务）。
            app.manage(zcode_hub.clone());
            // M2 远程接入：按设置恢复远程服务器（开机自启语义；内部用
            // tauri::async_runtime，无 runtime 上下文的主线程可安全调用）
            crate::remote::restore_on_launch();
            // C4：启动恢复接线（非阻塞）。先读系统存储恢复已保存授权，再启动同一 Hub
            // 的自动连接 worker；绝不在 Tauri 主线程等待保险箱/浏览器。Hub 未配置或
            // 远程未启用时 worker 现查前置条件后 no-op（零连接）。
            crate::remote::start_zcode_auto_connect_after_restore(zcode_hub);
            commands::autostart::initialize_on_first_launch(app.handle());
            // 用量账本：应用启动采集一次（按需路径，绝不进 3 秒轮询）
            crate::services::usage::collect::spawn_initial_collection();
            // 用量兜底 ticker：每「采集间隔 + 2 分钟」后台采一次，不依赖任何页面
            // （debug 构建默认关闭，TUVIS_USAGE_TICKER=1 可开，见 ticker.rs 文档）
            crate::services::usage::ticker::spawn_runtime();
            // P1-3（Round-7 Task 3）启动即恢复：扫描已登记实例的非终态开关记录，
            // 逐实例拉起本代驱动器（同代幂等；不依赖任何 UI 查询）——等待卸载/
            // 授权中的开关作业随应用启动续跑，不需要用户打开设置页。fail-soft：
            // 坏记录/装配失败只记日志，绝不阻断应用启动（设置页 view() 仍是次级
            // 恢复点）。经 tauri::async_runtime 包装：spawn_driver 内部 tokio::spawn
            // 需要运行时上下文，setup 主线程没有。
            tauri::async_runtime::spawn(async move {
                services::dsh_control::production::resume_switch_drivers_at_startup();
            });
            // T06 + R09：DSH 本机授权 IPC 服务随应用启动（发布 rendezvous，等插件
            // 主动连接；未绑定的连接只会得到待批挑战，零凭据——批准权在本机设置卡）。
            //
            // **失败隔离**：DSH 控制域是可选能力（坏了只影响远控卡，不影响其它
            // 工具），所以初始化失败一律只记日志、留降级标记——由
            // `dsh_remote_status()` 把原因码（如 DSH_IPC_STATE）如实显示为「域不可用
            // + 修复出口」，绝不 `expect` 拖垮整个应用启动（2026-10-29 审查 R09）。
            match services::dsh_control::production::production_auth_state() {
                Ok(auth) => {
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) = auth.serve().await {
                            log::warn!("dsh local ipc serve failed: {}", e.detail);
                        }
                    });
                }
                Err(failure) => {
                    // production_auth_state 内部已 warn 过（含具体码与 detail），
                    // 这里只记一行说明「应用继续启动」这一事实，不重复刷屏。
                    log::info!(
                        "dsh control domain unavailable at startup; app continues: {failure}"
                    );
                }
            }
            // TPS 短时抽样（2026-10-24 计划 Task 7）：调度/接收随 usage.enabled 总授权
            // 启停——关闭时每拍只读一行 settings（惯性，不改旧 usage 采集的启动时序）
            crate::services::tps::collector::spawn_runtime();
            crate::services::tps::body_runtime::spawn_production();
            // 公开价格：每 5 分钟检查一次 enabled && stale；未启用时零请求
            crate::services::usage::v2::pricing::spawn_pricing_refresh_loop();
            // 升级残留清理：Windows 升级流把安装包留在 %TEMP% 的
            // `{app}-*-updater-*` 目录（插件装完 exit(0) 不回收），启动即扫除
            crate::commands::updater::cleanup_updater_temp_dirs(app.handle());
            // H4：无头配置启动装配——把设置里的 watchdog 超时/并发上限落到运行期
            // （并发写进全局名额）。缺键 = 默认 600000ms / 2。
            // 不放在 `register_all_hooks` 那个早期闭包里：那条路径在 DB/设置层就绪前跑。
            crate::remote::init_headless_limits();
            Ok(())
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        // 开机自动启动（2026-10-11）：注册时携带 --tuvis-autostart 识别参数，
        // 插件把它写进平台自启项（注册表 Run 键 / launchd plist）
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![commands::autostart::AUTOSTART_ARG]),
        ))
        .plugin(plugins::system_tray::init())
        // 四页工作区导航（2026-10-26 计划 Task 7）：待导航目标队列（revision/ACK 语义见
        // services/workspace_navigation.rs；纯内存，不落盘）
        // DSH 远控控制面 hub（T09）：进程级单例——Tauri 与 RemoteState 取同一 Arc
        // （验收⑤由 dsh_store_test::production_hub_is_shared_by_tauri_and_remote 锁定）。
        .manage(services::dsh_control::production_hub())
        .manage(services::workspace_navigation::NavigationQueue::default());
    let builder = builder.invoke_handler(tauri::generate_handler![
        greet,
        // 物理坠落按应用重启归位的前端运行标记源（见上方 app_run_id 注释）
        app_run_id,
        update_tray_menu,
        refresh_tray,
        commands::session::get_all_sessions,
        commands::session::get_sessions_snapshot,
        // 扫描总线状态与「有人在看」心跳（前端档位跟随 / 可见性上报）
        commands::session::scan_bus_status,
        commands::session::scan_bus_watch,
        commands::session::focus_session,
        commands::session::focus_hwnd,
        commands::session::kill_session,
        commands::session::dismiss_session_card,
        // R1：一键清除批量隐藏/已读（N 张卡只补扫一次）
        commands::session::dismiss_session_cards,
        // M6R–M9R Task 11：R5 一键 resume（桌面卡「在电脑上打开」）
        commands::session::session_open,
        commands::notification::show_notification_window,
        // 2A：codex 信任门操作卡销账（前端操作卡按钮 ack）
        commands::notification::codex_trust_notice_ack,
        commands::pet::set_pet_visible,
        commands::pet::set_pet_always_on_top,
        commands::pet::pet_list_pets,
        commands::pet::pet_list_codex_pets,
        commands::pet::pet_scan,
        commands::pet::pet_read_manifest,
        commands::pet::pet_stage_from_folder,
        commands::pet::pet_stage_from_zip,
        commands::pet::pet_stage_from_codex,
        commands::pet::pet_stage_from_petdex,
        commands::pet::pet_stage_audio,
        commands::pet::pet_remove_staged_audio,
        commands::pet::pet_finalize_import,
        commands::pet::pet_cancel_import,
        commands::pet::pet_update_manifest,
        commands::pet::pet_rename_pet,
        commands::pet::pet_delete_pet,
        commands::pet::pet_add_voice_files,
        commands::pet::pet_remove_voice_file,
        commands::pet::pet_reveal_folder,
        commands::antigravity::list_antigravity_resources,
        commands::antigravity::change_antigravity_skill,
        commands::antigravity::list_antigravity_mcp,
        commands::antigravity::change_antigravity_mcp,
        commands::antigravity::list_antigravity_mcp_manual_recoveries,
        commands::antigravity::confirm_antigravity_mcp_manual_recovery,
        commands::antigravity::migrate_legacy_antigravity_mcp_recoveries,
        commands::antigravity::list_antigravity_cleanup_warnings,
        commands::antigravity::dismiss_antigravity_cleanup_warnings,
        commands::antigravity::check_antigravity_deployments,
        commands::antigravity::read_agy_shared,
        commands::antigravity::change_agy_shared,
        commands::antigravity::list_antigravity_instances,
        commands::antigravity::list_agy_cli_windows,
        commands::antigravity::check_agy_cli_connection,
        commands::antigravity::diagnose_agy_cli_connection,
        commands::antigravity::read_antigravity_cli_setup,
        commands::antigravity::recheck_antigravity_service,
        commands::antigravity::configure_antigravity_cli,
        commands::antigravity::repair_antigravity_cli_config,
        commands::antigravity::restore_antigravity_cli_config,
        #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
        commands::antigravity::approval::read_antigravity_approval,
        #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
        commands::antigravity::approval::change_antigravity_approval,
        commands::antigravity::read_antigravity_dev_test,
        commands::antigravity::set_antigravity_dev_test,
        commands::antigravity::change_agy_cli_target,
        commands::antigravity::change_antigravity_target,
        commands::antigravity::open_antigravity_official,
        commands::antigravity::refresh_antigravity_quota,
        commands::antigravity::list_antigravity_projects,
        commands::antigravity::select_antigravity_project,
        commands::antigravity::preview_antigravity_restore,
        commands::antigravity::list_antigravity_preset_scopes,
        commands::settings::install_antigravity_signal_channels,
        commands::settings::uninstall_antigravity_signal_channels,
        commands::resource::list_extensions_with_assignments,
        commands::resource::open_tool_resource,
        commands::resource::scan_native_resources,
        commands::resource::import_native_resources,
        commands::resource::list_frontmatter_suggestions,
        commands::resource::list_tool_resources,
        commands::resource::check_preset_compatibility,
        commands::resource::list_ssot_resources,
        commands::resource::scan_ledger_drift,
        commands::resource::reconcile_item,
        commands::resource::reconcile_tool_batch,
        commands::resource::scan_empty_dirs,
        commands::resource::clean_empty_dirs,
        commands::resource::reveal_dir,
        commands::resource::detect_duplicate_skills,
        commands::resource::cleanup_duplicate_skills,
        commands::resource::check_skill_target_type,
        commands::resource::disable_skill_for_tool,
        commands::resource::enable_skill_for_tool_cmd,
        commands::resource::import_mcp_to_ssot,
        commands::resource::save_mcp_config,
        commands::resource::detect_legacy_agents_links,
        commands::resource::migrate_legacy_agents_links,
        commands::preset::create_preset,
        commands::preset::get_preset,
        commands::preset::update_preset,
        commands::preset::restore_preset,
        commands::preset::get_active_preset,
        commands::preset::list_active_presets,
        commands::preset::get_tool_active_resources,
        commands::preset::preview_apply_preset,
        commands::preset::set_resource_binding,
        commands::preset::list_resource_bindings,
        commands::preset::delete_resource_binding,
        commands::preset::set_tool_resident,
        commands::preset::list_tool_residents,
        commands::preset::delete_preset,
        commands::preset::list_presets,
        commands::preset::apply_preset,
        commands::preset::deactivate_preset,
        commands::preset::apply_preset_to_subagent,
        commands::preset::deactivate_preset_from_subagent,
        commands::preset::get_preset_health,
        commands::preset::restore_stash_entry,
        commands::skill::list_repo_skills,
        commands::skill::install_skill,
        commands::skill::rescan_skills,
        commands::skill::assign_skill_to_subagent,
        commands::mcp::toggle_mcp_for_tool,
        commands::mcp::read_mcp_servers,
        commands::mcp::write_mcp_server,
        commands::mcp::remove_mcp_server,
        // 开机自动启动（2026-10-11）：真值源 = OS 侧插件状态，设置页与托盘共用
        commands::autostart::get_autostart_enabled,
        commands::autostart::set_autostart_enabled,
        commands::plugin::toggle_plugin_for_tool,
        commands::settings::get_setting,
        commands::settings::set_setting,
        commands::settings::opencode_interaction_policy_get,
        commands::settings::opencode_interaction_policy_status,
        commands::settings::opencode_interaction_policy_set,
        commands::settings::opencode_tui_observer_status,
        commands::settings::opencode_tui_observer_install,
        commands::settings::opencode_tui_observer_uninstall,
        commands::settings::opencode_bridge_status,
        commands::settings::opencode_bridge_install,
        commands::settings::opencode_bridge_uninstall,
        commands::settings::opencode_bridge_reload,
        commands::settings::opencode_remote_status,
        commands::settings::opencode_remote_set_enabled,
        commands::settings::opencode_remote_repair_plugins,
        commands::settings::opencode_remote_uninstall_plugins,
        commands::settings::set_theme,
        commands::settings::detect_tools,
        commands::settings::detect_subagents,
        // 2026-09-20：数据管理首版（移动端附件占用列出/清理——路径服务端解析，
        // 清理目标必须命中上传索引，不接受客户端任意路径）
        commands::data_management::list_attachment_projects,
        commands::data_management::clean_attachment_project,
        // DSH 本机管理 IPC（2026-10-29 计划 T05）：§2.4 九命令逐字
        //（管理命令不接受包名/命令/任意安装路径，目标由 identity 单源解析；
        // 绑定两命令 T06 前显式返回未接入。锁：commands/dsh.rs 自检 +
        // tests/dsh_commands_test.rs）
        commands::dsh::dsh_instance_list,
        commands::dsh::dsh_instance_select,
        commands::dsh::dsh_instance_status,
        commands::dsh::dsh_restart_host,
        commands::dsh::dsh_remote_status,
        commands::dsh::dsh_plugin_install,
        commands::dsh::dsh_plugin_repair,
        commands::dsh::dsh_plugin_uninstall,
        commands::dsh::dsh_plugin_job,
        commands::dsh::dsh_plugin_cancel,
        commands::dsh::dsh_binding_start,
        commands::dsh::dsh_binding_arm_intent,
        commands::dsh::dsh_binding_approve,
        commands::dsh::dsh_binding_rebind,
        commands::dsh::dsh_binding_revoke,
        commands::dsh::dsh_set_auto_adapt,
        commands::dsh::dsh_switch_get,
        commands::dsh::dsh_switch_enable,
        commands::dsh::dsh_switch_disable,
        commands::dsh::dsh_switch_repair,
        commands::settings::list_sub_agents,
        commands::settings::mark_session_read,
        commands::settings::get_tool_settings,
        commands::settings::update_tool_settings,
        // 2026-12-08：共用 CLI 程序定位（桌面设置页「程序定位」行；手机不下发）
        commands::settings::get_tool_program,
        commands::settings::set_tool_program,
        commands::settings::list_enabled_tools,
        // T5 信号健康度：per-tool hook 通道状态（设置页「信号健康度」分区按需查询）
        commands::settings::hook_signal_health,
        commands::screenshot::capture_window_screenshot,
        commands::screenshot::list_screenshots,
        commands::manifest::validate_manifest,
        commands::manifest::install_resource_from_manifest,
        commands::manifest::uninstall_resource,
        commands::manifest::get_store_index,
        remote::remote_toggle,
        remote::remote_status,
        // 三终端语言自适应（C-3）：前端推送桌面当前语言（远程端跟随的数据源）
        remote::set_desktop_language,
        remote::remote_confirm_public,
        remote::remote_devices,
        remote::remote_revoke_device,
        remote::remote_revoke_all_devices,
        // M5 A4：访问密码设置 / 重置设备 / 设备重命名（吊销收窄后的新口径命令）
        remote::remote_set_pin,
        remote::remote_reset_devices,
        remote::remote_rename_device,
        // M5 A5：三通道独立开关（旧 remote_set_channel 单值三选一已随之下线）
        remote::remote_toggle_channel,
        // §C2：Tailscale 首次配置引导一条龙（向导探测 + 单步触发）
        remote::remote_ts_probe,
        remote::remote_ts_run_step,
        remote::named::remote_named_probe,
        remote::named::remote_named_set_address,
        remote::named::remote_named_verify,
        // H3：无头注入总开关——默认关，翻转写审计 + 广播状态
        remote::remote_toggle_headless,
        // H4：无头子区另两件——watchdog 超时 + 全局并发上限
        remote::remote_set_headless_limits,
        // #172/T8：兼容发送（实验）——S1 起仅剩旧设置 UI 的记录值，不参与任何门
        remote::remote_toggle_compat_send,
        // S1：自动适配（新设置，缺省开）+ 适配状态 DTO
        remote::remote_toggle_codex_auto_adapt,
        remote::codex_adapt_status,
        // M2：Windows Codex App 文本两键偏好（原生线程优先 / Desktop IPC 文本兼容）。
        // 桌面设置页的唯一写入口；未注册时真实点击会 invoke 失败（浏览器 mock 掩盖）。
        remote::remote_set_windows_codex_text_preference,
        // M7 W5：桌面端写审计查看（最近 N 条，只读）
        inject::inject_list_audit,
        // 用量域（计划①）：采集 / 大看板 / 记录页 / CSV / 设置读写
        commands::usage::usage_collect,
        commands::usage::usage_collect_visible,
        commands::usage::usage_dashboard,
        commands::usage::usage_records,
        commands::usage::usage_export_csv,
        commands::usage::usage_get_settings,
        commands::usage::usage_set_settings,
        commands::usage_v2::usage_billing_get,
        commands::usage_v2::usage_billing_preview,
        commands::usage_v2::usage_billing_commit,
        commands::usage_v2::usage_billing_undo,
        commands::usage_v2::usage_identities,
        commands::usage_v2::usage_trend,
        commands::usage_v2::usage_distribution,
        commands::usage_v2::usage_pricing_get,
        commands::usage_v2::usage_pricing_set_enabled,
        commands::usage_v2::usage_pricing_refresh,
        commands::usage_v2::usage_pricing_catalog,
        commands::usage_v2::usage_costs,
        commands::usage_v2::usage_cost_export_csv,
        // 2026-12-09 用量看板四维 Task 3：分组趋势 / 分组费用（只读账本）
        commands::usage_v2::usage_grouped_trend,
        commands::usage_v2::usage_grouped_costs,
        // 2026-12-09 增量 Task 4：费用时序投影（只读账本）
        commands::usage_v2::usage_cost_trend,
        // Task 6：供应商别名 / 渠道选项 / 手动覆盖价
        commands::usage_v2::usage_provider_aliases_get,
        commands::usage_v2::usage_provider_alias_upsert,
        commands::usage_v2::usage_provider_alias_delete,
        commands::usage_v2::usage_channel_options,
        commands::usage_v2::usage_pricing_overrides_get,
        commands::usage_v2::usage_pricing_override_set,
        commands::usage_v2::usage_pricing_override_delete,
        // 2026-10-20 计划 Task 5：观察条目 / 模型条目配置 / 精选价目目录
        commands::usage_v2::usage_observed_entries_get,
        commands::usage_v2::usage_model_display_name_set,
        commands::usage_v2::usage_pricing_identity_set,
        commands::usage_v2::usage_pricing_catalog_search,
        commands::usage_v2::usage_pricing_auto_match,
        commands::usage_v2::usage_pricing_quote_get,
        // 导出落盘（计划①，契约 §3 新增）：文本/二进制写导出目录（2026-10-07 A2 起 = 系统下载目录）
        commands::export::export_save_text,
        commands::export::export_save_bytes,
        // TPS 短时抽样（2026-10-24 计划 Task 7）：调度/查询/视图租约/一次统计七命令
        //（Spec §6 IPC 契约逐字；锁：commands/tps.rs 自检 + tests/tps_sampling_test.rs）
        commands::tps::tps_snapshot,
        commands::tps::tps_points,
        commands::tps::tps_refresh,
        // V2 速度 dashboard（2026-10-26 计划 Task 6）：只读区间/桶聚合
        commands::tps::tps_speed_dashboard,
        commands::tps::tps_tokenizer_estimate_set_enabled,
        commands::tps::tps_view_heartbeat,
        commands::tps::tps_install_preview,
        commands::tps::tps_install_apply,
        commands::tps::tps_uninstall,
        // 四页工作区导航（2026-10-26 计划 Task 7）：跨窗「打开用量详情」→ 主窗页签
        //（先存后 emit + 唤醒既有主窗；队列状态由上方先于 invoke_handler 的
        // .manage(NavigationQueue) 注册，见本函数开头）
        commands::workspace::workspace_request_navigation,
        commands::workspace::workspace_peek_navigation,
        commands::workspace::workspace_ack_navigation,
        // 升级检查（prerelease 渠道）：GitHub 发现层 + 动态端点一键升级
        commands::updater::check_for_github_update,
        commands::updater::install_github_update,
        // ZCode 官方远控链接配置（A4）：桌面端读写，服务端单点校验、读取即复验；
        // 手机只经配对门内 GET /m/api/v1/official-control 读取，无写接口
        commands::zcode_remote::zcode_remote_config_get,
        commands::zcode_remote::zcode_remote_config_set,
        // ZCode 统一控制（T7.1 C2a / C4）：桌面入口只回 ConnectionView/AuthStatus，
        // 绝不回凭据；同一 Arc 已在上方 manage（与 RemoteState 共用）。
        commands::zcode_remote::zcode_control_authorize,
        commands::zcode_remote::zcode_control_connect,
        commands::zcode_remote::zcode_control_disconnect,
        commands::zcode_remote::zcode_control_status,
        commands::zcode_remote::zcode_control_auth_status,
        commands::zcode_remote::zcode_control_forget_authorization,
        // T8.2 仅 debug 证据构建：桌面发放单次验收许可（普通构建不编入本命令，
        // generate_handler 对条目上的 cfg 属性生效；手机侧无对应 HTTP 入口）。
        #[cfg(all(feature = "zcode-bridge-evidence", debug_assertions))]
        commands::zcode_remote::zcode_control_arm_evidence,
    ]);

    // 仅 release 构建注册 updater（评审 I3 修正，2026-10-08）：
    // 原先的 TAURI_SIGNING_PRIVATE_KEY 运行时门（8dc1147）防的是「conf 里还是占位
    // URL」时代——现在 conf 已是真实端点+公钥，且签名私钥仅构建期需要（bundler 签
    // latest.json 用），终端用户机器运行时不存在该变量；保留 env 门会让所有用户的
    // 应用内升级恒失败。debug 构建仍不注册（无签名产物可验，install 命令有降级提示）
    #[cfg(not(debug_assertions))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());

    // M4：退出钩子（spec §8 应用退出清理子进程与电源锁）——旧 `.run(ctx)` 无事件回调，
    // 改为 build + run 回调：RunEvent::Exit 时停对外通道（M5 A5 隧道双通道 stop_all +
    // §C1 tailscale::stop_all；kill_on_drop 兜不住进程级退出）与电源锁（caffeinate
    // kill / 执行状态清除 + 磁盘代设还原），不留孤儿进程、不失电源锁
    let app = builder
        .build(context)
        .expect("error while building tauri application");
    app.run(move |_app, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            exit_cleanup();
        }
    });
}

#[cfg(not(test))]
static REPO_STARTUP_RECOVERY_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

// 单测为每个用例建立独立的仓库与数据库。恢复门也必须隔离，避免另一个夹具的
// 预期冲突临时阻止正常安装。实际程序仍由进程内所有线程共用一把门。
#[cfg(test)]
thread_local! {
    static REPO_STARTUP_RECOVERY_ERROR: std::sync::Mutex<Option<String>> = const { std::sync::Mutex::new(None) };
}

fn with_recovery_gate<R>(f: impl FnOnce(&std::sync::Mutex<Option<String>>) -> R) -> R {
    #[cfg(test)]
    {
        REPO_STARTUP_RECOVERY_ERROR.with(f)
    }
    #[cfg(not(test))]
    {
        f(&REPO_STARTUP_RECOVERY_ERROR)
    }
}

pub(crate) fn check_repo_startup_recovery_ready() -> Result<(), String> {
    with_recovery_gate(|gate| {
        if let Ok(slot) = gate.lock() {
            if let Some(ref err) = *slot {
                return Err(format!(
                    "REPO_STARTUP_RECOVERY_FAILED: 仓库启动恢复尚未完成，已阻止资源变更: {err}"
                ));
            }
        }
        Ok(())
    })
}

fn record_repo_recovery_error(err: Option<String>) {
    with_recovery_gate(|gate| {
        if let Ok(mut slot) = gate.lock() {
            *slot = err;
        }
    });
}

#[cfg(test)]
pub(crate) fn set_repo_startup_recovery_error_for_test(err: Option<String>) {
    record_repo_recovery_error(err);
}

#[cfg(test)]
#[test]
fn agy_p1_independent_recovery_fixtures_do_not_block_each_other() {
    set_repo_startup_recovery_error_for_test(Some("isolated conflict".into()));
    assert!(check_repo_startup_recovery_ready().is_err());
    std::thread::spawn(|| assert!(check_repo_startup_recovery_ready().is_ok()))
        .join()
        .unwrap();
    assert!(check_repo_startup_recovery_ready().is_err());
    set_repo_startup_recovery_error_for_test(None);
}

pub(crate) fn dispatch_startup_if_primary(
    is_primary: bool,
    db: &std::sync::Mutex<rusqlite::Connection>,
    spawn_maintenance: impl FnOnce(bool),
) -> bool {
    if !is_primary {
        return false;
    }
    let repo_recovery_ok = run_startup_repo_recovery(db).is_ok();
    spawn_maintenance(repo_recovery_ok);
    true
}

pub(crate) fn run_startup_repo_recovery(
    db: &std::sync::Mutex<rusqlite::Connection>,
) -> Result<(), String> {
    let _guard = services::resource::antigravity::actions::lock_skill_mutations();
    let res = {
        let conn = db.lock().map_err(|_| {
            "ANTIGRAVITY_DB_LOCK_FAIL: startup repo recovery lock failed".to_string()
        })?;
        services::skill::repo_tx::recover_repo_ops(&conn)
    };
    record_repo_recovery_error(res.as_ref().err().cloned());
    if let Err(ref err) = res {
        log::error!("repo startup recovery failed; skipping repo scan/import: {err}");
    }
    res
}

fn run_startup_background_maintenance(repo_recovery_ok: bool) {
    // 清扫 .import-staging 崩溃残留（issue #32-3）：必须先于增量导入/补链执行
    services::pet::sweep_staging();
    // 预设 v2：孤儿暂存回移 + 注册表回填（先于导入/补链，保证表口径就绪）
    services::preset::stash::recover_orphans();
    for msg in services::preset::check_snapshot_invariants() {
        log::warn!("预设快照不变量违背: {}", msg);
    }
    if repo_recovery_ok {
        {
            let _guard = services::resource::antigravity::actions::lock_skill_mutations();
            services::resource::backfill_registry();
            for d in services::resource::reconcile::scan_drift() {
                log::warn!("[漂移{}] {} {}", d.kind, d.extension_id, d.path);
            }
        }
        services::auto_import_extensions(false);
        {
            let _guard = services::resource::antigravity::actions::lock_skill_mutations();
            services::sync_imported_skill_links();
        }
    } else {
        log::warn!("skipping backfill/auto_import/sync because repo startup recovery is pending/conflicted");
    }
    // Antigravity 原生部署事务恢复与部署差异检查（与仓库事务恢复分离）。
    for msg in services::resource::antigravity::actions::startup_check() {
        log::warn!("antigravity startup check: {}", msg);
    }
}

#[cfg(test)]
pub(crate) fn run_startup_sequence_with(
    home: &std::path::Path,
    db: &std::sync::Mutex<rusqlite::Connection>,
    post_repo_recovery: impl FnOnce(),
) -> Result<Vec<String>, String> {
    run_startup_repo_recovery(db)?;
    post_repo_recovery();
    let _guard = services::resource::antigravity::actions::lock_skill_mutations();
    let conn = db
        .lock()
        .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    let enabled =
        crate::database::dao::agent_tool::get_tool_enabled_checked_conn(&conn, "antigravity")?;
    services::resource::antigravity::actions::scan_deployments_report(home, &conn, enabled)
}

/// 退出清理四件套：停对外通道（隧道 + tailscale Funnel）、收 `tailscale login`
/// 等待者与放电源锁。RunEvent::Exit 与 Windows 应用内升级共用——插件安装路径
/// 内部直接 `process::exit(0)`，不经过事件循环，靠 commands::updater 安装链上
/// 的 `on_before_exit` 钩子调用本函数，保证不留孤儿进程、不失电源锁。
pub(crate) fn exit_cleanup() {
    crate::remote::antigravity_control::runtime::shutdown();
    crate::remote::tunnel::stop_all();
    // T7.1 C2b：退出断开唯一 ZCode 控制 Hub（推进代际、关 relay/计时器）。
    // 退出专用**静默**入口：只释放并清位，绝不补唤醒自动连接——退出时 remote.enabled/
    // auto 意图/内存 JWT 可能都还有效，普通入口的 P2-5 补唤醒会真的新开 relay。
    // 重启需显式 connect（不自动重连）。
    crate::remote::disconnect_zcode_hub_silent();
    // TPS 接收器随进程退出而停（Spec §5「Tuvis真正退出就停止接收，不增系统守护进程」）
    crate::services::tps::receiver::shutdown();
    crate::services::tps::body_runtime::shutdown_production();
    // §C1 修复轮 1 Finding 2②：Funnel 无子进程可 kill_on_drop（守护 =
    // 轮询线程 + tailscaled 常驻配置），进程退出必须显式撤 + 收 DESIRED
    crate::remote::tailscale::stop_all();
    // I1（2026-10-08 架构评审）：`tailscale login` 的等待者**不是通道**，
    // stop_all 收不到它——它是本模块唯一长期存在的子进程（`--timeout 15s` 有界，
    // 但 15 秒内 兔维斯 退出就是一个孤儿进程）。kill + wait 收掉；并进
    // exit_cleanup 后升级安装路径（on_before_exit）同样不孤儿化它。
    crate::remote::tailscale::cancel_login_attempt();
    crate::remote::power::release();
    // H4：在飞无头进程**优雅关闭**——整树终结，不留孤儿。与隧道同一退出钩子；
    // Windows 侧 Job 句柄（KILL_ON_JOB_CLOSE）是兜底，即使本钩子没跑到也不留孤儿。
    let killed = crate::inject::headless::runner::shutdown_inflight();
    if killed > 0 {
        log::info!("退出：已终结 {killed} 个在飞无头进程树");
    }
}

#[cfg(test)]
mod candidate_asset_protocol_tests {
    use super::*;
    use tauri::utils::config::{AssetProtocolConfig, FsScope};

    fn request(uri: &str) -> http::Request<Vec<u8>> {
        http::Request::builder().uri(uri).body(Vec::new()).unwrap()
    }

    #[test]
    fn candidate_asset_protocol_is_fixed_403_with_empty_body() {
        for uri in [
            "asset://localhost/C:/Windows/win.ini",
            "asset://localhost/../../etc/passwd",
            "https://asset.localhost/%2e%2e/%2e%2e/secret",
        ] {
            let response = candidate_asset_protocol_response(request(uri));
            assert_eq!(response.status(), http::StatusCode::FORBIDDEN, "{uri}");
            assert!(response.body().is_empty(), "{uri}");
        }
    }

    #[test]
    fn candidate_asset_protocol_never_reads_the_requested_file() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.txt");
        std::fs::write(&secret, b"candidate-asset-sentinel").unwrap();
        let uri = format!(
            "asset://localhost/{}",
            secret.to_string_lossy().replace('\\', "/")
        );
        let response = candidate_asset_protocol_response(request(&uri));
        assert_eq!(response.status(), http::StatusCode::FORBIDDEN);
        assert!(response.body().is_empty());
        assert!(!response.body().starts_with(b"candidate-asset-sentinel"));
    }

    /// 构造一份只用于谓词测试的最小配置。
    ///
    /// 注意：这里刻意把 `enable` 设成 **false** —— 运行时 Context 里的 `enable`
    /// 恒为 false（codegen 丢弃该字段），谓词不得依赖它。
    fn config_with(identifier: &str, scope: FsScope) -> tauri::utils::config::Config {
        let mut config: tauri::utils::config::Config =
            serde_json::from_value(serde_json::json!({"identifier": identifier})).unwrap();
        config.app.security.asset_protocol = AssetProtocolConfig {
            enable: false,
            scope,
        };
        config
    }

    #[test]
    fn candidate_asset_protocol_requires_proof_identity_and_empty_list_scope() {
        const UIA: &str = "com.jarvis.tuvis.windows-uia-candidate";
        const DEV: &str = "com.jarvis.tuvis.windows-codex-native-dev";
        let empty = || FsScope::AllowedPaths(Vec::new());

        // 正例：证明匹配 + Context 身份匹配 + 字面空数组 scope。
        // 即使运行时 `enable` 为 false（codegen 的真实行为），也必须通过。
        for identifier in [UIA, DEV] {
            assert!(
                candidate_asset_protocol_is_deny_all(
                    Some(identifier),
                    identifier,
                    &config_with(identifier, empty())
                ),
                "{identifier} 应通过"
            );
        }

        // 正例：把运行时 enable 改成 true，结论不变（该字段不参与判定）。
        for identifier in [UIA, DEV] {
            let mut config = config_with(identifier, empty());
            config.app.security.asset_protocol.enable = true;
            assert!(
                candidate_asset_protocol_is_deny_all(Some(identifier), identifier, &config),
                "{identifier} 在 enable=true 时结论应不变"
            );
        }

        // 负例：无构建期证明。
        assert!(!candidate_asset_protocol_is_deny_all(
            None,
            UIA,
            &config_with(UIA, empty())
        ));

        // 负例：串用另一个候选的证明。
        assert!(!candidate_asset_protocol_is_deny_all(
            Some(DEV),
            UIA,
            &config_with(UIA, empty())
        ));
        assert!(!candidate_asset_protocol_is_deny_all(
            Some(UIA),
            DEV,
            &config_with(DEV, empty())
        ));

        // 负例：Context 身份失配（证明说的候选 ≠ 实际 Context 的 identifier）。
        assert!(!candidate_asset_protocol_is_deny_all(
            Some(UIA),
            UIA,
            &config_with(DEV, empty())
        ));

        // 负例：非空 scope。即使 enable=true 也不得放行。
        for identifier in [UIA, DEV] {
            let mut config = config_with(
                identifier,
                FsScope::AllowedPaths(vec![std::path::PathBuf::from("$HOME/.tuvis/pets/**")]),
            );
            config.app.security.asset_protocol.enable = true;
            assert!(
                !candidate_asset_protocol_is_deny_all(Some(identifier), identifier, &config),
                "{identifier} 非空 scope 必须拒绝"
            );
        }

        // 负例：对象形式的空 scope（`{"allow":[]}` 反序列化成 `FsScope::Scope`）。
        for identifier in [UIA, DEV] {
            let mut config = config_with(
                identifier,
                FsScope::Scope {
                    allow: Vec::new(),
                    deny: Vec::new(),
                    require_literal_leading_dot: None,
                },
            );
            config.app.security.asset_protocol.enable = true;
            assert!(
                !candidate_asset_protocol_is_deny_all(Some(identifier), identifier, &config),
                "{identifier} 对象形式空 scope 必须拒绝"
            );
        }
    }

    /// 两份受控 overlay 都必须显式写 `enable: true` 与 `scope: []`。
    ///
    /// 类型化配置无法区分「显式写出」与「来自默认值」，所以这里直接查源码 JSON。
    #[test]
    fn candidate_overlays_declare_explicit_deny_all_asset_protocol() {
        let (path, identifier) = (
            "../../scripts/tauri.windows-codex-native-dev.conf.json",
            "com.jarvis.tuvis.windows-codex-native-dev",
        );
        // 只为断言「显式声明」；文件内容由 cargo 的 include_str! 固定在编译期。
        let raw = include_str!("../../scripts/tauri.windows-codex-native-dev.conf.json");
        let overlay: serde_json::Value = serde_json::from_str(raw).unwrap();
        assert_eq!(
            overlay["identifier"],
            serde_json::json!(identifier),
            "{path}"
        );
        let asset = overlay["app"]["security"]["assetProtocol"].clone();
        assert_eq!(asset["enable"], serde_json::json!(true), "{path}");
        assert_eq!(asset["scope"], serde_json::json!([]), "{path}");
    }

    /// 本构建的证明与运行时守卫必须一致：候选构建 → 证明匹配且守卫通过；
    /// 非候选构建 → 证明为 None 且守卫对任何候选都拒绝。
    #[test]
    fn candidate_asset_protocol_proof_matches_this_build() {
        let candidates = ["com.jarvis.tuvis.windows-codex-native-dev"];
        let context: tauri::Context<tauri::Wry> = super::app_tauri_context();
        let runtime_identifier = context.config().identifier.clone();
        let is_candidate = candidates.contains(&runtime_identifier.as_str());

        if is_candidate {
            assert_eq!(
                CANDIDATE_ASSET_PROTOCOL_PROOF,
                Some(runtime_identifier.as_str()),
                "候选构建必须生成与自身 identifier 匹配的证明"
            );
            assert!(
                candidate_asset_protocol_is_deny_all(
                    CANDIDATE_ASSET_PROTOCOL_PROOF,
                    CANDIDATE_ASSET_PROTOCOL_PROOF.expect("候选构建必有证明"),
                    context.config(),
                ),
                "候选构建的证明、Context 身份与空 scope 必须同时成立"
            );
        } else {
            assert_eq!(
                CANDIDATE_ASSET_PROTOCOL_PROOF, None,
                "非候选构建不得生成候选证明"
            );
            for identifier in candidates {
                assert!(
                    !candidate_asset_protocol_is_deny_all(
                        CANDIDATE_ASSET_PROTOCOL_PROOF,
                        identifier,
                        &config_with(identifier, FsScope::AllowedPaths(Vec::new())),
                    ),
                    "非候选构建对 {identifier} 必须拒绝"
                );
            }
        }
    }
}

#[cfg(test)]
#[cfg(test)]
mod candidate_guard_tests;
mod scan_bus_start_order_tests {
    #[test]
    fn scan_bus_starts_after_app_handle_and_before_remote_listener_restore() {
        let src = include_str!("lib.rs");
        let app_handle = src.find("APP_HANDLE.set(app.handle().clone())").unwrap();
        let scan_bus = src
            .find("crate::adapter::scan_bus::start(app.handle().clone())")
            .unwrap();
        let remote = src.find("crate::remote::restore_on_launch();").unwrap();
        let wakeup = src
            .find("crate::adapter::wakeup::spawn_runtime();")
            .unwrap();

        assert!(app_handle < scan_bus, "Scan Bus 启动前必须先落位 AppHandle");
        assert!(scan_bus < remote, "远控 listener 恢复前必须先启动 Scan Bus");
        assert!(scan_bus < wakeup, "wakeup runtime 必须在 Scan Bus 之后启动");
    }

    #[test]
    fn versioned_session_snapshot_command_is_registered() {
        let src = include_str!("lib.rs");
        assert!(
            src.contains("commands::session::get_all_sessions,"),
            "旧会话命令必须保留兼容"
        );
        assert!(
            src.contains("commands::session::get_sessions_snapshot"),
            "前端读取 versioned snapshot 的 Tauri command 必须注册"
        );
    }

    /// P1-3（Round-7 Task 3）：开关驱动器启动恢复必须挂在 setup 装配段（归属器
    /// 安装之后、授权 IPC serve 之前），且经 tauri::async_runtime 包装（spawn_driver
    /// 内部 tokio::spawn 需要运行时上下文）。源码级锁：拆掉装配即红。
    #[test]
    fn switch_driver_startup_resume_is_wired_in_setup() {
        let src = include_str!("lib.rs");
        let attributor = src
            .find("install_instance_attributor()")
            .expect("归属器安装（setup 段锚点）必须存在");
        let resume = src
            .find("resume_switch_drivers_at_startup()")
            .expect("开关驱动器启动恢复必须接线");
        let async_wrap =
            src[resume.saturating_sub(120)..resume].contains("tauri::async_runtime::spawn");
        assert!(
            async_wrap,
            "启动恢复必须经 tauri::async_runtime 包装（tokio 运行时上下文）"
        );
        let auth_serve = src
            .find("production_auth_state()")
            .expect("授权域启动装配（setup 段锚点）必须存在");
        assert!(
            attributor < resume && resume < auth_serve,
            "启动恢复必须先于授权域装配段（attributor 之后）：{attributor} < {resume} < {auth_serve}"
        );
    }
}

#[cfg(test)]
mod agy_r5_i02_tests {
    use crate::{commands, run_startup_sequence_with, services};

    fn init_file_db(path: &std::path::Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::antigravity::ensure_tables_conn(&conn).unwrap();
        conn
    }

    #[test]
    fn agy_r5_i02_startup_recovers_old_moved_without_reinstall() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let src_v1 = tmp.path().join("v1");
        let src_v2 = tmp.path().join("v2");
        std::fs::create_dir_all(&src_v1).unwrap();
        std::fs::write(src_v1.join("SKILL.md"), "# V1\n").unwrap();
        std::fs::create_dir_all(&src_v2).unwrap();
        std::fs::write(src_v2.join("SKILL.md"), "# V2\n").unwrap();

        {
            let conn = init_file_db(&db_path);
            let ext1 = crate::database::ExtensionRecord {
                id: "skill-demo".into(),
                kind: "skill".into(),
                name: "demo".into(),
                description: None,
                source_path: String::new(),
                source_url: None,
                version: None,
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            };
            services::skill::repo_tx::install_skill_package(
                &home,
                &conn,
                services::skill::repo_tx::RepoSkillInstallArgs {
                    source_dir: &src_v1,
                    rel_name: "demo",
                    overwrite: false,
                    manifest: None,
                    ext: ext1.clone(),
                    sync_if_changed: false,
                },
            )
            .unwrap();

            services::skill::repo_tx::set_repo_tx_hook_for_test(Some(Box::new(|pt| {
                if pt == services::skill::repo_tx::RepoTxHookPoint::AfterOldMoved {
                    return Err("SIMULATED_CRASH_OLD_MOVED".into());
                }
                Ok(())
            })));
            // 模拟进程直接崩溃：直接写一个未回收的 old_moved 记录并跳过自动回滚
            services::skill::repo_tx::set_repo_tx_hook_for_test(None);
            let dest = home.join(".tuvis/skills/demo");
            let bak = home.join(".tuvis/skills/.agm-bak-crash1");
            let stg = home.join(".tuvis/skills/.agm-stage-crash1");
            let old_d = services::resource::antigravity::package::digest_package(&dest).unwrap();
            let old_id =
                services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
            std::fs::rename(&dest, &bak).unwrap();
            std::fs::create_dir_all(&stg).unwrap();
            std::fs::write(stg.join("SKILL.md"), "# V2\n").unwrap();
            let new_d = services::resource::antigravity::package::digest_package(&stg).unwrap();
            let new_id = services::resource::antigravity::deploy::target_fs_identity(&stg).unwrap();
            crate::database::dao::antigravity::upsert_skill_repo_op_conn(
                &conn,
                &crate::database::dao::antigravity::SkillRepoOpRecord {
                    op_id: "crash-old-moved".into(),
                    dest_path: dest.to_string_lossy().into(),
                    staging_path: stg.to_string_lossy().into(),
                    backup_path: Some(bak.to_string_lossy().into()),
                    old_digest: Some(old_d),
                    old_identity: Some(old_id),
                    new_digest: new_d,
                    new_identity: new_id,
                    phase: "old_moved".into(),
                    home_path: home.to_string_lossy().into(),
                    ext_id: Some("skill-demo".into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed: false,
                },
            )
            .unwrap();
        }

        // 重启：重新打开 SQLite 文件并走真实启动编排
        let db = std::sync::Mutex::new(init_file_db(&db_path));
        let mut post_called = false;
        run_startup_sequence_with(&home, &db, || post_called = true).unwrap();
        assert!(post_called);
        assert_eq!(
            std::fs::read_to_string(home.join(".tuvis/skills/demo/SKILL.md")).unwrap(),
            "# V1\n"
        );
        let conn = db.lock().unwrap();
        assert!(
            crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn agy_r5_i02_startup_recovers_new_placed_without_reinstall() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let src_v1 = tmp.path().join("v1");
        std::fs::create_dir_all(&src_v1).unwrap();
        std::fs::write(src_v1.join("SKILL.md"), "# V1\n").unwrap();

        {
            let conn = init_file_db(&db_path);
            let ext1 = crate::database::ExtensionRecord {
                id: "skill-demo".into(),
                kind: "skill".into(),
                name: "demo".into(),
                description: None,
                source_path: String::new(),
                source_url: None,
                version: None,
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            };
            services::skill::repo_tx::install_skill_package(
                &home,
                &conn,
                services::skill::repo_tx::RepoSkillInstallArgs {
                    source_dir: &src_v1,
                    rel_name: "demo",
                    overwrite: false,
                    manifest: None,
                    ext: ext1,
                    sync_if_changed: false,
                },
            )
            .unwrap();

            let dest = home.join(".tuvis/skills/demo");
            let bak = home.join(".tuvis/skills/.agm-bak-crash2");
            let stg = home.join(".tuvis/skills/.agm-stage-crash2");
            let old_d = services::resource::antigravity::package::digest_package(&dest).unwrap();
            let old_id =
                services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
            std::fs::rename(&dest, &bak).unwrap();
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(dest.join("SKILL.md"), "# V2\n").unwrap();
            let new_d = services::resource::antigravity::package::digest_package(&dest).unwrap();
            let new_id =
                services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
            crate::database::dao::antigravity::upsert_skill_repo_op_conn(
                &conn,
                &crate::database::dao::antigravity::SkillRepoOpRecord {
                    op_id: "crash-new-placed".into(),
                    dest_path: dest.to_string_lossy().into(),
                    staging_path: stg.to_string_lossy().into(),
                    backup_path: Some(bak.to_string_lossy().into()),
                    old_digest: Some(old_d),
                    old_identity: Some(old_id),
                    new_digest: new_d,
                    new_identity: new_id,
                    phase: "new_placed".into(),
                    home_path: home.to_string_lossy().into(),
                    ext_id: Some("skill-demo".into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed: false,
                },
            )
            .unwrap();
        }

        let db = std::sync::Mutex::new(init_file_db(&db_path));
        run_startup_sequence_with(&home, &db, || {}).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join(".tuvis/skills/demo/SKILL.md")).unwrap(),
            "# V1\n"
        );
    }

    #[test]
    fn agy_r5_i02_resource_ops_blocked_while_repo_recovery_pending_conflict() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let dest = home.join(".tuvis/skills/demo");
        let bak = home.join(".tuvis/skills/.agm-bak-conflict");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("SKILL.md"), "# EXT_MODIFIED\n").unwrap();
        std::fs::create_dir_all(&bak).unwrap();
        std::fs::write(bak.join("SKILL.md"), "# V1\n").unwrap();

        let db = std::sync::Mutex::new(init_file_db(&db_path));
        {
            let conn = db.lock().unwrap();
            crate::database::dao::antigravity::upsert_skill_repo_op_conn(
                &conn,
                &crate::database::dao::antigravity::SkillRepoOpRecord {
                    op_id: "conflict-1".into(),
                    dest_path: dest.to_string_lossy().into(),
                    staging_path: home
                        .join(".tuvis/skills/.agm-stg-none")
                        .to_string_lossy()
                        .into(),
                    backup_path: Some(bak.to_string_lossy().into()),
                    old_digest: Some("d-old".into()),
                    old_identity: Some("id-old".into()),
                    new_digest: "d-new".into(),
                    new_identity: "id-new".into(),
                    phase: "new_placed".into(),
                    home_path: home.to_string_lossy().into(),
                    ext_id: Some("skill-demo".into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed: false,
                },
            )
            .unwrap();
        }

        // 启动恢复应失败并跳过后续维护
        let mut post_called = false;
        let err = run_startup_sequence_with(&home, &db, || post_called = true).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert!(!post_called);

        // 此时收到资源重扫请求也必须被拒绝且保留现场
        let sources = vec![crate::services::resource::SkillScanSource::Tool {
            id: "claude".into(),
            dir: home.join(".claude/skills"),
        }];
        let rescan_err =
            commands::skill::rescan_skills_with(&home, &db, &sources, &[], false).unwrap_err();
        assert!(
            rescan_err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"),
            "{rescan_err}"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "# EXT_MODIFIED\n"
        );
    }

    #[test]
    fn agy_r5_i02_startup_recovery_idempotent_across_restarts() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let db = std::sync::Mutex::new(init_file_db(&db_path));
        run_startup_sequence_with(&home, &db, || {}).unwrap();
        run_startup_sequence_with(&home, &db, || {}).unwrap();
    }

    #[test]
    fn agy_r5_i02_startup_recovery_preserves_state_on_external_conflict() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let dest = home.join(".tuvis/skills/demo");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("SKILL.md"), "# USER_LOCAL\n").unwrap();

        {
            let conn = init_file_db(&db_path);
            crate::database::dao::antigravity::upsert_skill_repo_op_conn(
                &conn,
                &crate::database::dao::antigravity::SkillRepoOpRecord {
                    op_id: "ext-conflict".into(),
                    dest_path: dest.to_string_lossy().into(),
                    staging_path: home.join(".tuvis/skills/.agm-stg").to_string_lossy().into(),
                    backup_path: None,
                    old_digest: None,
                    old_identity: None,
                    new_digest: "expected-new-d".into(),
                    new_identity: "expected-new-id".into(),
                    phase: "new_placed".into(),
                    home_path: home.to_string_lossy().into(),
                    ext_id: Some("skill-demo".into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed: false,
                },
            )
            .unwrap();
        }

        let db = std::sync::Mutex::new(init_file_db(&db_path));
        let err = run_startup_sequence_with(&home, &db, || {}).unwrap_err();
        assert!(err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "# USER_LOCAL\n"
        );
        let conn = db.lock().unwrap();
        assert_eq!(
            crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn)
                .unwrap()
                .len(),
            1
        );
    }
}

#[cfg(test)]
mod agy_r6_j01_tests {
    use crate::{run_startup_sequence_with, services};

    fn init_file_db(path: &std::path::Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::antigravity::ensure_tables_conn(&conn).unwrap();
        conn
    }

    struct HookReset;
    impl Drop for HookReset {
        fn drop(&mut self) {
            services::skill::repo_tx::set_repo_tx_hook_for_test(None);
        }
    }

    struct ResumeGuard(Option<std::sync::mpsc::Sender<()>>);
    impl ResumeGuard {
        fn release(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    impl Drop for ResumeGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[test]
    fn agy_r6_j01_startup_recovery_runs_only_inside_single_instance_setup_not_before_plugin() {
        let lib_src = include_str!("lib.rs");
        let run_start = lib_src
            .find("pub fn run()")
            .expect("pub fn run() not found");
        let run_end = lib_src[run_start..]
            .find("static REPO_STARTUP_RECOVERY_ERROR")
            .map(|offset| run_start + offset)
            .expect("end of run() not found");
        let run_body = &lib_src[run_start..run_end];

        let db_init_pos = run_body
            .find("database::init()")
            .expect("database::init() not found in run()");
        let single_instance_pos = run_body
            .find("tauri_plugin_single_instance::init")
            .expect("tauri_plugin_single_instance::init not found in run()");
        let setup_pos = run_body
            .find(".setup(")
            .expect(".setup( not found in run()");
        let recovery_pos = run_body
            .find("dispatch_startup_if_primary(true,")
            .expect("dispatch_startup_if_primary(true, not found in run()");
        let maintenance_pos = run_body
            .find("run_startup_background_maintenance(")
            .expect("run_startup_background_maintenance( not found in run()");

        assert!(db_init_pos < single_instance_pos);
        assert!(single_instance_pos < setup_pos);
        assert!(
            recovery_pos > setup_pos,
            "run_startup_repo_recovery must run inside .setup() after single_instance admission, not before plugin registration"
        );
        assert!(
            maintenance_pos > setup_pos,
            "run_startup_background_maintenance must run inside .setup() after single_instance admission, not before plugin registration"
        );
        assert!(recovery_pos <= maintenance_pos);
    }

    #[test]
    fn agy_r6_j01_secondary_instance_denied_leaves_primary_in_progress_op_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let db_path = tmp.path().join("tuvis.db");
        let src_v1 = tmp.path().join("v1");
        let src_v2 = tmp.path().join("v2");
        std::fs::create_dir_all(&src_v1).unwrap();
        std::fs::write(src_v1.join("SKILL.md"), "# A1\n").unwrap();
        std::fs::create_dir_all(&src_v2).unwrap();
        std::fs::write(src_v2.join("SKILL.md"), "# A2\n").unwrap();

        // 1) 主实例 A 先安装 A1
        {
            let conn = init_file_db(&db_path);
            let ext1 = crate::database::ExtensionRecord {
                id: "skill-j01".into(),
                kind: "skill".into(),
                name: "demo".into(),
                description: None,
                source_path: String::new(),
                source_url: None,
                version: Some("1.0.0".into()),
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            };
            services::skill::repo_tx::install_skill_package(
                &home,
                &conn,
                services::skill::repo_tx::RepoSkillInstallArgs {
                    source_dir: &src_v1,
                    rel_name: "demo",
                    overwrite: false,
                    manifest: None,
                    ext: ext1,
                    sync_if_changed: false,
                },
            )
            .unwrap();
        }

        // 2) 主实例 A 发起 A2 覆盖安装并暂停在 new_placed 状态
        let (paused_tx, paused_rx) = std::sync::mpsc::channel::<()>();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
        let mut resume_guard = ResumeGuard(Some(resume_tx));
        let home_a = home.clone();
        let db_path_a = db_path.clone();
        let src_v2_a = src_v2.clone();
        let handle_a = std::thread::spawn(move || {
            let _reset = HookReset;
            services::skill::repo_tx::set_repo_tx_hook_for_test(Some(Box::new(move |pt| {
                if pt == services::skill::repo_tx::RepoTxHookPoint::AfterNewPlaced {
                    let _ = paused_tx.send(());
                    let _ = resume_rx.recv_timeout(std::time::Duration::from_secs(5));
                }
                Ok(())
            })));
            let conn_a = init_file_db(&db_path_a);
            let ext2 = crate::database::ExtensionRecord {
                id: "skill-j01".into(),
                kind: "skill".into(),
                name: "demo".into(),
                description: None,
                source_path: String::new(),
                source_url: None,
                version: Some("2.0.0".into()),
                tags: None,
                suite: None,
                source_tool: None,
                is_native: false,
            };
            services::skill::repo_tx::install_skill_package(
                &home_a,
                &conn_a,
                services::skill::repo_tx::RepoSkillInstallArgs {
                    source_dir: &src_v2_a,
                    rel_name: "demo",
                    overwrite: true,
                    manifest: None,
                    ext: ext2,
                    sync_if_changed: false,
                },
            )
        });

        paused_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("primary A did not reach AfterNewPlaced");

        // 确认 A 处于 new_placed 暂停态
        let dest = home.join(".tuvis/skills/demo");
        assert_eq!(
            std::fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "# A2\n"
        );
        let new_placed_identity =
            services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();

        // 3) 模拟未获主实例准入资格的次实例 B：直接通过生产门禁函数 dispatch_startup_if_primary(false, ...) 验证零恢复/零维护副作用
        let db_b = std::sync::Mutex::new(init_file_db(&db_path));
        let mut b_maintenance_ran = false;
        let dispatched = super::dispatch_startup_if_primary(false, &db_b, |_| {
            b_maintenance_ran = true;
        });
        assert!(
            !dispatched,
            "secondary instance without primary admission must be rejected"
        );
        assert!(
            !b_maintenance_ran,
            "secondary instance B without primary admission must not run startup recovery or maintenance"
        );

        // 校验 A 的操作日志与 new_placed 目录身份完好
        {
            let conn_check = init_file_db(&db_path);
            let ops =
                crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn_check).unwrap();
            assert_eq!(ops.len(), 1, "primary A op log must remain intact");
            assert_eq!(ops[0].phase, "new_placed");
            assert!(!ops[0].committed);
            assert_eq!(
                services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap(),
                new_placed_identity
            );
            assert_eq!(
                std::fs::read_to_string(dest.join("SKILL.md")).unwrap(),
                "# A2\n"
            );
        }

        // 4) 放行 A 继续提交，应正常落位 A2
        resume_guard.release();
        handle_a.join().unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "# A2\n"
        );
        {
            let conn_check = init_file_db(&db_path);
            assert!(
                crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn_check)
                    .unwrap()
                    .is_empty()
            );
            let exts = crate::database::list_extensions_on(&conn_check).unwrap();
            assert_eq!(exts.len(), 1);
            assert_eq!(exts[0].version.as_deref(), Some("2.0.0"));
        }

        // 5) 另测 A 真正退出后，新主实例（获得准入资格）能正常恢复未提交现场
        let src_v3 = tmp.path().join("v3");
        std::fs::create_dir_all(&src_v3).unwrap();
        std::fs::write(src_v3.join("SKILL.md"), "# A3\n").unwrap();
        {
            let conn_crash = init_file_db(&db_path);
            let bak = home.join(".tuvis/skills/.agm-bak-crash-j01");
            let stg = home.join(".tuvis/skills/.agm-stage-crash-j01");
            let old_d = services::resource::antigravity::package::digest_package(&dest).unwrap();
            let old_id =
                services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
            std::fs::rename(&dest, &bak).unwrap();
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(dest.join("SKILL.md"), "# A3\n").unwrap();
            let new_d = services::resource::antigravity::package::digest_package(&dest).unwrap();
            let new_id =
                services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
            crate::database::dao::antigravity::upsert_skill_repo_op_conn(
                &conn_crash,
                &crate::database::dao::antigravity::SkillRepoOpRecord {
                    op_id: "crash-j01-new-placed".into(),
                    dest_path: dest.to_string_lossy().into(),
                    staging_path: stg.to_string_lossy().into(),
                    backup_path: Some(bak.to_string_lossy().into()),
                    old_digest: Some(old_d),
                    old_identity: Some(old_id),
                    new_digest: new_d,
                    new_identity: new_id,
                    phase: "new_placed".into(),
                    home_path: home.to_string_lossy().into(),
                    ext_id: Some("skill-j01".into()),
                    store_entry_id: None,
                    store_prev_existed: false,
                    store_prev_entry_json: None,
                    store_new_entry_json: None,
                    committed: false,
                },
            )
            .unwrap();
        }

        let db_new_primary = std::sync::Mutex::new(init_file_db(&db_path));
        let mut new_primary_post_called = false;
        run_startup_sequence_with(&home, &db_new_primary, || new_primary_post_called = true)
            .unwrap();
        assert!(new_primary_post_called);
        assert_eq!(
            std::fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "# A2\n"
        );
    }
}

// ==== Task 1：启动阶段 NQ 分流的源码级锁 ====
#[cfg(test)]
mod nq_task1_startup_split_tests {
    #[test]
    fn nq_split_precedes_generic_scan_bus_start() {
        let src = include_str!("lib.rs");
        let nq = src
            .find("codex_native_queue_identity::established().is_some()")
            .expect("启动阶段必须先判 NQ 运行态");
        let scan = src
            .find("crate::adapter::scan_bus::start(app.handle().clone())")
            .expect("普通实例仍须启动通用 Scan Bus");
        let remote = src.find("crate::remote::restore_on_launch();").unwrap();
        assert!(nq < scan, "NQ 分流必须早于通用 scan_bus::start");
        assert!(scan < remote, "普通路径启动顺序不得改变");

        let assembly = include_str!("remote/mod.rs");
        assert!(
            assembly.contains("established().map(|rt| rt.locator.a_session_source())"),
            "生产装配必须以已建立运行态的定位器提供 A 专用会话源"
        );
    }
}

#[cfg(test)]
mod tests_r4_wp3;

#[cfg(test)]
mod tests_r5;
