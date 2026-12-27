// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // R6-0：原生队列隔离读者的**第一分支**。必须在 `lib::run()` / Tauri / 日志 /
    // 数据库 / 监听 / 配对 / CLI / monitor 之前分派；命中唯一保留参数后无论成功
    // 与否都立即退出，绝不落回主应用。仅在编入 `codex-native-queue-core`（含正式版）
    // 或 debug 候选/测试特性时编入。
    #[cfg(all(
        any(windows, target_os = "macos"),
        any(
            feature = "codex-native-queue-core",
            all(
                debug_assertions,
                any(
                    feature = "native-queue-phase1-candidate",
                    feature = "native-queue-reader-tests",
                    feature = "native-queue-e2e",
                    feature = "windows-codex-dev-scope"
                )
            )
        )
    ))]
    if let Some(exit_code) =
        multi_agents_manager_lib::remote::codex_native_queue_reader::dispatch_process_args(
            std::env::args_os(),
        )
    {
        std::process::exit(exit_code);
    }
    // 反向门（fail-closed）：本构建**未编入**隔离读者时，保留参数不得被当成
    // 普通启动参数落进 Tauri 主应用。按 R6 计划，未编入 reader 的构建遇到
    // `--tuvis-nq-reader-v1` 必须非零退出，绝不启动日志/建库/监听/配对。
    #[cfg(not(all(
        any(windows, target_os = "macos"),
        any(
            feature = "codex-native-queue-core",
            all(
                debug_assertions,
                any(
                    feature = "native-queue-phase1-candidate",
                    feature = "native-queue-reader-tests",
                    feature = "native-queue-e2e",
                    feature = "windows-codex-dev-scope"
                )
            )
        )
    )))]
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg == std::ffi::OsStr::new("--tuvis-nq-reader-v1"))
    {
        eprintln!("tuvis: native-queue reader is not compiled into this build");
        std::process::exit(11);
    }
    #[cfg(any(target_os = "macos", windows))]
    if let Some(code) = multi_agents_manager_lib::dispatch_supervisor() {
        std::process::exit(code)
    }
    #[cfg(target_os = "macos")]
    if multi_agents_manager_lib::remote::api::antigravity_create::run_terminal_child() {
        return;
    }
    multi_agents_manager_lib::run()
}
