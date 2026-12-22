// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(target_os = "macos")]
    if multi_agents_manager_lib::remote::api::antigravity_create::run_terminal_child() {
        return;
    }
    multi_agents_manager_lib::run()
}
