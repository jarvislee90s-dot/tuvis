//! 只处理本次明确批准或拒绝，任何异常交还宿主原策略。
#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(not(debug_assertions))]
compile_error!("tuvis-agy-approval is restricted to development builds");
#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
#[path = "../services/antigravity_control/approval_bridge.rs"]
mod approval_bridge;
fn main() {
    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    {
        std::panic::set_hook(Box::new(|_| {}));
        let _ = std::panic::catch_unwind(approval_bridge::run_helper);
    }
}
