//! macOS Accessibility 极窄 Stop 按钮定位与单次 AXPress（任务 11-B）。
//!
//! 复用 `services/codex_desktop_ax_bindings.rs` 原语：
//! - 仅读 `AXWindows` / `AXChildren` / `AXRole` / `AXEnabled` / `AXDescription` / `AXTitle` / `action_names`
//! - 唯一命中后最多执行一次 `perform_action(elem, "AXPress")`
//! - 不访问剪贴板、不读写文本属性、不碰审批或提交按钮。

#![cfg(target_os = "macos")]

use crate::services::codex_desktop_ax_bindings::{
    cf_equal, is_process_trusted, retain_element, AXUIElement, AxApplication, AxElementGuard,
};
use crate::services::codex_desktop_ipc::transport::unix::{
    app_bundle_prefix, is_official_codex_bundle,
};

use super::{
    evaluate_window_match, is_allowed_stop_label, StopLocateStatus, StopPressOutcome,
    WindowMatchDecision, WindowTitleEntry, MAX_WALK_DEPTH, MAX_WALK_NODES,
};

/// 核验目标 PID 归属官方 `com.openai.codex` bundle（复用 transport::unix 判据）。
fn verify_official_codex_pid(pid: u32) -> bool {
    let Ok(output) = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let comm = String::from_utf8_lossy(&output.stdout);
    let trimmed = comm.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(bundle) = app_bundle_prefix(trimmed) else {
        return false;
    };
    is_official_codex_bundle(&bundle)
}

/// 只读探测目标 Codex 宿主进程窗口内是否存在唯一 Stop 按钮。
pub fn probe_stop_button(pid: i32, target_hint: Option<&str>) -> StopLocateStatus {
    if pid <= 0 {
        return StopLocateStatus::Unavailable;
    }
    if !verify_official_codex_pid(pid as u32) {
        return StopLocateStatus::Unavailable;
    }
    if !is_process_trusted() {
        return StopLocateStatus::AxPermissionRequired;
    }
    let Some(app) = AxApplication::new(pid as u32) else {
        return StopLocateStatus::Unavailable;
    };
    let Some(win_elems) = (unsafe { app.attribute_elements(app.as_element(), "AXWindows") }) else {
        return StopLocateStatus::NotFound;
    };
    let titles: Vec<WindowTitleEntry> = win_elems
        .iter()
        .map(|&win| WindowTitleEntry {
            title: unsafe { app.attribute_string(win, "AXTitle") }.unwrap_or_default(),
        })
        .collect();
    let win_idx = match evaluate_window_match(&titles, target_hint) {
        WindowMatchDecision::Unique(idx) => idx,
        WindowMatchDecision::NotFound => return StopLocateStatus::NotFound,
        WindowMatchDecision::AmbiguousWindow => return StopLocateStatus::AmbiguousWindow,
    };
    let Some(target_win) = win_elems.get(win_idx) else {
        return StopLocateStatus::NotFound;
    };
    let matches = unsafe { find_stop_buttons(&app, target_win) };
    match matches.len() {
        0 => StopLocateStatus::NotFound,
        1 => StopLocateStatus::Ready,
        _ => StopLocateStatus::Ambiguous,
    }
}

/// 单次触发唯一 Stop 按钮。仅当窗口唯一且候选按钮恰好 1 个时调用 `AXPress` 一次。
pub fn press_stop_once(pid: i32, target_hint: Option<&str>) -> StopPressOutcome {
    if pid <= 0 {
        return StopPressOutcome::Unavailable;
    }
    if !verify_official_codex_pid(pid as u32) {
        return StopPressOutcome::Unavailable;
    }
    if !is_process_trusted() {
        return StopPressOutcome::AxPermissionRequired;
    }
    let Some(app) = AxApplication::new(pid as u32) else {
        return StopPressOutcome::Unavailable;
    };
    let Some(win_elems) = (unsafe { app.attribute_elements(app.as_element(), "AXWindows") }) else {
        return StopPressOutcome::NotFound;
    };
    let titles: Vec<WindowTitleEntry> = win_elems
        .iter()
        .map(|&win| WindowTitleEntry {
            title: unsafe { app.attribute_string(win, "AXTitle") }.unwrap_or_default(),
        })
        .collect();
    let win_idx = match evaluate_window_match(&titles, target_hint) {
        WindowMatchDecision::Unique(idx) => idx,
        WindowMatchDecision::NotFound => return StopPressOutcome::NotFound,
        WindowMatchDecision::AmbiguousWindow => return StopPressOutcome::AmbiguousWindow,
    };
    let Some(target_win) = win_elems.get(win_idx) else {
        return StopPressOutcome::NotFound;
    };
    let matches = unsafe { find_stop_buttons(&app, target_win) };
    match matches.len() {
        0 => StopPressOutcome::NotFound,
        1 => {
            let guard = &matches[0];
            let ok = unsafe { app.perform_action(guard.get(), "AXPress") };
            if ok {
                StopPressOutcome::Pressed
            } else {
                StopPressOutcome::PressFailed
            }
        }
        _ => StopPressOutcome::Ambiguous,
    }
}

/// 在给定窗口根内有界 DFS 搜索满足语义白名单的唯一 Stop `AXButton`。
/// 带 `cf_equal` 环保护、最大深度 `MAX_WALK_DEPTH`、最大节点 `MAX_WALK_NODES`。
unsafe fn find_stop_buttons(app: &AxApplication, root: AXUIElement) -> Vec<AxElementGuard> {
    let mut found: Vec<AxElementGuard> = Vec::new();
    let mut visited: Vec<AxElementGuard> = Vec::new();
    let mut stack: Vec<(AxElementGuard, usize)> = Vec::new();
    let mut seen_nodes: usize = 0;

    stack.push((AxElementGuard::from_owned(retain_element(root)), 0));

    while let Some((node, depth)) = stack.pop() {
        if seen_nodes >= MAX_WALK_NODES {
            break;
        }
        seen_nodes += 1;
        let raw = node.get();
        if visited.iter().any(|v| cf_equal(v.get(), raw)) {
            continue;
        }
        visited.push(AxElementGuard::from_owned(retain_element(raw)));

        let role = app.role(raw).unwrap_or_default();
        if role == "AXButton" {
            let enabled = app.attribute_bool(raw, "AXEnabled").unwrap_or(false);
            if enabled {
                let desc = app.attribute_string(raw, "AXDescription").unwrap_or_default();
                let title = app.attribute_string(raw, "AXTitle").unwrap_or_default();
                let matched_label =
                    is_allowed_stop_label(&desc) || is_allowed_stop_label(&title);
                if matched_label && app.action_names(raw).iter().any(|a| a == "AXPress") {
                    found.push(AxElementGuard::from_owned(retain_element(raw)));
                    if found.len() >= 2 {
                        return found;
                    }
                }
            }
        }

        if depth >= MAX_WALK_DEPTH {
            continue;
        }
        let children = app.children(raw);
        for &child in children.iter().rev() {
            stack.push((AxElementGuard::from_owned(retain_element(child)), depth + 1));
        }
    }
    found
}
