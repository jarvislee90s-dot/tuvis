pub mod agent_tool;
pub mod approval_wait;
pub mod archive;
pub mod base_snapshot;
pub mod board_hidden;
pub mod codex_actions;
pub mod codex_interactions;
pub mod codex_ipc_probe;
// Windows 官方 Codex App 原生队列的持久事实 DAO：与 `remote::codex_native_queue*`
// **整族同门控**。该文件引用 `codex_native_queue_delivery` 的阶段枚举与事实结构，
// 家族未编入时必须一起消失，否则普通 Windows debug/release 会悬空。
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
                feature = "windows-codex-dev-scope",
                test
            )
        )
    )
))]
pub mod codex_native_queue;
pub(crate) mod codex_question_display;
// #239 的原 scope 复用正式 reader wire 类型，只编入 Windows ordinary 产品路径。
#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) mod codex_windows_stop_attempt;
pub mod extension;
pub mod heartbeat_seen;
pub mod inject_queue;
pub mod inject_relay_barrier;
pub mod opencode_action_arbitration;
pub mod opencode_action_timings;
pub mod opencode_actions;
pub(crate) mod opencode_bridge_retired;
pub(crate) mod opencode_creates;
pub mod opencode_outbox;
pub mod opencode_pinned_windows;
pub(crate) mod opencode_reselect;
pub mod opencode_upload_objects;
pub(crate) mod opencode_windows_window_routes;
pub mod preset;
pub mod question_attempt;
pub mod question_wait;
pub mod resource_binding;
pub mod session;
pub mod settings;
pub mod speed;
pub mod stash;
pub mod tool_resident;
pub mod tps;
pub mod tps_estimate;
pub mod unread;
pub mod usage;
pub mod usage_alias;
pub mod usage_billing;
pub mod usage_model_config;
pub mod write_audit;
pub mod zcode_capability;
