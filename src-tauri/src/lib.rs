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
pub mod remote;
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 候选隔离启动守卫（2026-11-13 裁决）：先取 Tauri Context 识别 identifier，
    // 候选构建在任何日志/数据库/资源/Hook/桥接/远程恢复**之前**核验隔离启动条件；
    // 不满足 → 「请通过候选启动脚本打开」并立即退出。真实构建 identifier 不同，
    // 本分支恒跳过（行为零变化）。
    let context = tauri::generate_context!();
    if context.config().identifier == candidate_guard::CANDIDATE_IDENTIFIER {
        let env = candidate_guard::CandidateStartupEnv::from_process_env();
        if let Err(error) =
            candidate_guard::verify_candidate_startup(&env, std::env::current_exe().ok())
        {
            candidate_guard::exit_as_candidate(&error);
        }
    }
    // 日志**写文件**而非 stderr（2026-10-03 终端污染事故）：debug exe 以分离方式
    // 启动时没有自己的控制台，AttachConsole 读屏/注入期间其它线程的 stderr 写入
    // 会落进**被附加的外部终端**（活体实证：claude TUI 表单行被 兔维斯 WARN 日志
    // 覆盖 → 屏读解析失败 → 自由作答中止）。写 ~/.tuvis/logs/mam.log 彻底杜绝，
    // 且日志可回查。文件打不开（权限等）→ 回落 stderr（旧行为）。
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    let opened = dirs::home_dir().and_then(|h| {
        let dir = h.join(".tuvis").join("logs");
        let _ = std::fs::create_dir_all(&dir);
        let log = dir.join("mam.log");
        // **5MB 轮转**（评审 M4）：info 级每轮扫描都有行，无上限会无限膨胀——
        // 超限把当前文件挪去 mam.log.old（单代轮转，够回查）再重新开
        if let Ok(meta) = std::fs::metadata(&log) {
            if meta.len() > 5 * 1024 * 1024 {
                let _ = std::fs::rename(&log, dir.join("mam.log.old"));
            }
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .ok()
    });
    let _ = match opened {
        Some(file) => builder
            .target(env_logger::Target::Pipe(Box::new(file)))
            .try_init(),
        None => builder.try_init(), // 回落 stderr：终端污染可能复发（M4 申报——可检测）
    };
    // **panic 消息也写日志文件**（评审 M3）：默认 panic hook 写 stderr，AttachConsole
    // 竞态下同样会污染外部终端。包一层：先落文件再交还原 hook。
    let panic_target = dirs::home_dir().map(|h| h.join(".tuvis").join("logs").join("mam.log"));
    // 默认 hook 在**非 panicking 时**先取下保存——hook 内调用 take_hook 在新版
    // Rust 会 panic（cannot modify the panic hook from a panicking thread），
    // 递归 panic 直接 abort 且吞掉真实错误（12:47 启动实录）
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(path) = &panic_target {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                use std::io::Write;
                let _ = writeln!(f, "[PANIC] {info}");
            }
        }
        default_hook(info);
    }));
    database::init();
    monitor::hooks::register_all_hooks();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_focus();
                let _ = window.unminimize();
                let _ = window.show();
            }
        }))
        .setup(|app| {
            // J01：仅在获得单实例主实例资格后（.setup() 内）才允许同步执行仓库事务恢复，
            // 完成后再派发后台维护，防止次实例在准入前误回滚主实例正在提交的包。
            match database::dao::antigravity_control::start_global(&database::connection::DB) {
                Ok(true) => (),
                Ok(false) => log::warn!("Antigravity 控制恢复失败，已隔离待恢复记录"),
                Err(_) => log::warn!("Antigravity 控制恢复屏障未确认，本次启动保持关闭"),
            }
            dispatch_startup_if_primary(true, &database::connection::DB, |repo_recovery_ok| {
                std::thread::spawn(move || {
                    run_startup_background_maintenance(repo_recovery_ok);
                });
            });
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
            // 在 dev 模式下自动打开 devtools，启用 CDP 远程调试
            #[cfg(debug_assertions)]
            {
                if let Some(window) = app.get_webview_window("main") {
                    window.open_devtools();
                }
            }
            // 桌宠窗口：延迟创建（spec §4.1）。不能在 setup 里立即建——Windows 上主窗口
            // WebView2 控制器初始化期存在竞态，立即创建会偶发 E_INVALIDARG 且被
            // tauri 吞错成幽灵窗口（详见 commands/pet.rs 模块注释）；延迟 800ms 避开
            let pet_handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(800));
                if let Err(e) = commands::pet::create_pet_window(&pet_handle) {
                    log::warn!("pet window create failed: {}", e);
                }
            });
            // M4：全局句柄落位（先于 restore_on_launch——隧道自启即可发通知）
            let _ = crate::remote::events::APP_HANDLE.set(app.handle().clone());
            // 会话扫描总线必须早于远控 listener 恢复：首个远程读取即使撞上首扫，
            // 也会等待成功快照，而不会把初始化中的 degraded 空结果当成真实空列表。
            crate::adapter::scan_bus::start(app.handle().clone());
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
        commands::antigravity::change_agy_cli_target,
        commands::antigravity::change_antigravity_target,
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
    app.run(|_app, event| {
        if let tauri::RunEvent::Exit = event {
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
    { REPO_STARTUP_RECOVERY_ERROR.with(f) }
    #[cfg(not(test))]
    { f(&REPO_STARTUP_RECOVERY_ERROR) }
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
    std::thread::spawn(|| assert!(check_repo_startup_recovery_ready().is_ok())).join().unwrap();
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
        let conn = db
            .lock()
            .map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL: startup repo recovery lock failed".to_string())?;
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
    let conn = db.lock().map_err(|_| "ANTIGRAVITY_DB_LOCK_FAIL".to_string())?;
    let enabled = crate::database::dao::agent_tool::get_tool_enabled_checked_conn(&conn, "antigravity")?;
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
            let old_id = services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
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
        assert!(crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn).unwrap().is_empty());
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
            let old_id = services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
            std::fs::rename(&dest, &bak).unwrap();
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(dest.join("SKILL.md"), "# V2\n").unwrap();
            let new_d = services::resource::antigravity::package::digest_package(&dest).unwrap();
            let new_id = services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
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
                    staging_path: home.join(".tuvis/skills/.agm-stg-none").to_string_lossy().into(),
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
        let rescan_err = commands::skill::rescan_skills_with(&home, &db, &sources, &[], false)
            .unwrap_err();
        assert!(rescan_err.contains("ANTIGRAVITY_DEPLOY_CONFLICT"), "{rescan_err}");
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
            crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn).unwrap().len(),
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
        let run_start = lib_src.find("pub fn run()").expect("pub fn run() not found");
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
        assert_eq!(std::fs::read_to_string(dest.join("SKILL.md")).unwrap(), "# A2\n");
        let new_placed_identity =
            services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();

        // 3) 模拟未获主实例准入资格的次实例 B：直接通过生产门禁函数 dispatch_startup_if_primary(false, ...) 验证零恢复/零维护副作用
        let db_b = std::sync::Mutex::new(init_file_db(&db_path));
        let mut b_maintenance_ran = false;
        let dispatched = super::dispatch_startup_if_primary(false, &db_b, |_| {
            b_maintenance_ran = true;
        });
        assert!(!dispatched, "secondary instance without primary admission must be rejected");
        assert!(
            !b_maintenance_ran,
            "secondary instance B without primary admission must not run startup recovery or maintenance"
        );

        // 校验 A 的操作日志与 new_placed 目录身份完好
        {
            let conn_check = init_file_db(&db_path);
            let ops = crate::database::dao::antigravity::list_skill_repo_ops_conn(&conn_check).unwrap();
            assert_eq!(ops.len(), 1, "primary A op log must remain intact");
            assert_eq!(ops[0].phase, "new_placed");
            assert!(!ops[0].committed);
            assert_eq!(
                services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap(),
                new_placed_identity
            );
            assert_eq!(std::fs::read_to_string(dest.join("SKILL.md")).unwrap(), "# A2\n");
        }

        // 4) 放行 A 继续提交，应正常落位 A2
        resume_guard.release();
        handle_a.join().unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("SKILL.md")).unwrap(), "# A2\n");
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
            let old_id = services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
            std::fs::rename(&dest, &bak).unwrap();
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(dest.join("SKILL.md"), "# A3\n").unwrap();
            let new_d = services::resource::antigravity::package::digest_package(&dest).unwrap();
            let new_id = services::resource::antigravity::deploy::target_fs_identity(&dest).unwrap();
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
        run_startup_sequence_with(&home, &db_new_primary, || new_primary_post_called = true).unwrap();
        assert!(new_primary_post_called);
        assert_eq!(std::fs::read_to_string(dest.join("SKILL.md")).unwrap(), "# A2\n");
    }
}
