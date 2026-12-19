// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // R6-0：原生队列隔离读者的**第一分支**。必须在 `lib::run()` / Tauri / 日志 /
    // 数据库 / 监听 / 配对 / CLI / monitor 之前分派；命中唯一保留参数后无论成功
    // 与否都立即退出，绝不落回主应用。只有 Windows debug 且相关特性打开时编入，
    // 普通发行/非 Windows 不存在此分支。
    #[cfg(all(
        any(windows, target_os = "macos"),
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope",
            feature = "windows-codex-native-core",
            feature = "windows-codex-ordinary-native-dev",
            feature = "codex-native-queue-core",
            feature = "codex-ordinary-native-dev"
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
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope",
            feature = "windows-codex-native-core",
            feature = "windows-codex-ordinary-native-dev",
            feature = "codex-native-queue-core",
            feature = "codex-ordinary-native-dev"
        )
    )))]
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg == std::ffi::OsStr::new("--tuvis-nq-reader-v1"))
    {
        eprintln!("tuvis: native-queue reader is not compiled into this build");
        std::process::exit(11);
    }
    multi_agents_manager_lib::run()
}
