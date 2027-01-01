//! OpenCode 原生交互（macOS 首批）。
//!
//! 本模块只承载 OpenCode 默认后台 service 的原生读写：发现、传输、投影、动作与
//! 答题校验按计划逐任务拆分到独立文件。设计依据
//! `docs/engineering/specs/2026-11-01-OpenCode原生功能总表.md`。

#[cfg(all(feature = "opencode-coordinator-tests", not(debug_assertions)))]
compile_error!("opencode-coordinator-tests is forbidden in release builds");

/// D24（2026-12-23 修订，2026-12-25 用户裁决维持不变）：在未取得可靠、终端可见且
/// 真正生效的原生 `steer` 语义证据前，不得仅凭 OpenAPI 声明向前端显示运行中插队或
/// 放行后端 `PromoteInbox` / 运行中 `steer` 写请求。
pub(in crate::services::opencode_native) const NATIVE_STEER_SEMANTICS_PROVEN: bool = false;

pub mod actions;
pub mod attribution_evidence;
pub mod binding_gate;
#[cfg(any(windows, target_os = "macos", test))]
mod binding_key;
#[cfg(test)]
mod binding_key_contract_tests;
// 生产仅在 release Windows 与 macOS（正式构建直调 SecItemAdd，debug/test 用受控隔离后端）
// 编入；Windows debug 构建行为保持不变。
#[cfg(any(all(windows, not(debug_assertions)), target_os = "macos", test))]
mod binding_key_init;
#[cfg(test)]
mod binding_key_init_contract_tests;
#[cfg(any(all(windows, not(debug_assertions)), target_os = "macos", test))]
mod install_key_registry;
// macOS 绑定密钥存储（release 直调原生 SecItemAdd；debug/test 默认隔离，绝不触碰真实钥匙串）。
#[cfg(target_os = "macos")]
mod binding_key_macos;
#[cfg(target_os = "macos")]
pub(crate) use binding_key_macos::retry_read_macos_binding_key;
// 凭据库实现只在 release、Windows 构建编入；调试/测试构建用注入密钥，绝不触碰真实保险箱。
#[cfg(all(windows, not(debug_assertions)))]
mod binding_key_windows;
pub mod bridge;
pub(crate) mod bridge_core;
pub mod bridge_install;
pub mod budget;
pub mod client;
pub mod connectivity;
pub mod contract;
pub mod discovery;
pub mod forms;
#[cfg(windows)]
pub(crate) mod history_restore_windows;
#[cfg(test)]
mod install_key_registry_sqlite_tests;
pub(crate) mod lifecycle;
#[cfg(all(target_os = "macos", feature = "opencode-coordinator-tests"))]
pub use lifecycle::delivery::DeliveryFacts;
#[cfg(target_os = "macos")]
mod macos_process;
#[cfg(target_os = "macos")]
pub(crate) use macos_process::process_creation;
#[cfg(all(test, target_os = "macos"))]
mod macos_m4_n4;
#[cfg(target_os = "macos")]
mod macos_send;
#[cfg(target_os = "macos")]
mod macos_tcp_table;
pub(crate) mod managed_admission;
pub mod outbox;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) mod owned_pending;
pub(crate) mod peer_target;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) mod platform_target;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use platform_target::process_creation_to_unix_ms;
pub mod policy;
pub mod projection;
pub(crate) mod revoked_archive;
pub mod types;
#[cfg(windows)]
pub(crate) mod windows_admission;
#[cfg(windows)]
mod windows_target;
#[cfg(windows)]
pub(crate) use windows_target::process_creation;
/// 仅测试/夹具：为显式构造的 pid 声明进程创建时刻（不代替真实进程事实）。
#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
pub use windows_target::{
    clear_process_creation_for_tests, set_process_creation_for_tests, FixtureObservationBackend,
    FixtureProcessPermit, FixtureProcessRole,
};

pub use actions::{
    abandon_reasons, action_codes, reason_words, NativeActionStore, ReserveOutcome,
    NOT_ACCEPTED_EVIDENCE,
};
/// 写门锁定窗口身份：装门测试缝（`arm_binding_gate_for_tests`）的类型面。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub use binding_gate::{LockedWindow, LockedWindowLookup};
#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
pub use bridge::fail_next_release_for_tests;
pub use bridge::{BridgePaths, BridgeRuntime, BridgeStatus, ConfirmedTarget, OwnershipProof};
pub use bridge_install::{BridgeInstall, BridgeInstallStatus};
pub use client::{NativeClient, NativeWriteReply};
pub use connectivity::ConnectivityStage;
pub use contract::{evaluate_contract, parse_form};
pub use discovery::{
    bind_session, discover, discover_explicit_client, explicit_service_identity, production_input,
    production_input_from, state_file_for,
};
pub use forms::{same_form_context, validate_answers};
/// 仅测试：跨文件共享的「内存假服务」串行锁（Task 6 冷启动用例）。
#[cfg(all(test, any(windows, target_os = "macos")))]
pub(crate) use projection::windows_projection_test_serial_for_tests;
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub use projection::BridgeStartHold;
#[cfg(any(windows, target_os = "macos"))]
pub use projection::WindowsSubscriptionState;
pub use projection::{
    project_messages, ExplicitEnv, ExplicitEvidenceSources, ExplicitInfoFetch, ExplicitScan,
    NativeHub, RouteClaim, ROUTE_DECLINED_LEGACY_PENDING,
};
pub use types::*;
