//! macOS Accessibility 极窄 Stop 按钮定位与单次 AXPress（任务 11-B）。
//!
//! 复用 `services/codex_desktop_ax_bindings.rs` 原语：
//! - 仅读 `AXWindows` / `AXChildren` / `AXRole` / `AXEnabled` / `AXDescription` / `AXTitle` / `action_names`
//! - 唯一命中后最多执行一次 `perform_action(elem, "AXPress")`
//! - 不访问剪贴板、不读写文本属性、不碰审批或提交按钮。

#![cfg(target_os = "macos")]

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::services::codex_desktop_ax_bindings::{
    cf_equal, cf_hash_of, is_process_trusted, retain_element, AXUIElement, AxApplication,
    AxElementGuard,
};
use crate::services::codex_desktop_ipc::transport::unix::{
    app_bundle_prefix, is_official_codex_bundle,
};

use super::{
    evaluate_continue_candidates, evaluate_window_match, is_allowed_continue_label,
    is_allowed_stop_label, StopLocateStatus, StopPressOutcome, WindowMatchDecision,
    WindowTitleEntry, MAX_WALK_DEPTH, MAX_WALK_NODES,
};

const APP_PID_CACHE_TTL: Duration = Duration::from_secs(10);

fn app_pid_cache() -> &'static Mutex<HashMap<u32, (u32, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, (u32, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// 从任意 Codex 会话 PID（可能是子进程 `codex app-server` / `exec-server`）
/// 沿父链向上解析到所属官方 `com.openai.codex` 主 App 进程 PID（带 10s TTL + 验活缓存）。
/// macOS Accessibility 仅对主 App 进程（`<X>.app/Contents/MacOS/<bin>`）有效。
fn resolve_official_codex_app_pid(start_pid: u32) -> Option<u32> {
    if start_pid == 0 {
        return None;
    }
    if let Ok(cache) = app_pid_cache().lock() {
        if let Some(&(cached_app_pid, cached_at)) = cache.get(&start_pid) {
            if cached_at.elapsed() < APP_PID_CACHE_TTL && pid_is_alive(cached_app_pid) {
                return Some(cached_app_pid);
            }
        }
    }
    let resolved = resolve_official_codex_app_pid_uncached(start_pid);
    if let Ok(mut cache) = app_pid_cache().lock() {
        if let Some(app_pid) = resolved {
            cache.insert(start_pid, (app_pid, Instant::now()));
        } else {
            cache.remove(&start_pid);
        }
    }
    resolved
}

fn resolve_official_codex_app_pid_uncached(start_pid: u32) -> Option<u32> {
    if start_pid == 0 {
        return None;
    }
    let mut cur = start_pid;
    for _ in 0..8 {
        let out = std::process::Command::new("/bin/ps")
            .args(["-p", &cur.to_string(), "-o", "ppid=,comm="])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let line = String::from_utf8_lossy(&out.stdout);
        let trimmed = line.trim();
        let split_at = trimmed.find(char::is_whitespace)?;
        let ppid_str = &trimmed[..split_at];
        let comm = trimmed[split_at..].trim();
        if !comm.is_empty()
            && !comm.contains("/Helpers/")
            && !comm.contains("/Frameworks/")
            && !comm.contains("/Resources/")
            && comm.contains(".app/Contents/MacOS/")
        {
            if let Some(bundle) = app_bundle_prefix(comm) {
                if is_official_codex_bundle(&bundle) {
                    return Some(cur);
                }
            }
        }
        let ppid: u32 = ppid_str.parse().ok()?;
        if ppid <= 1 || ppid == cur {
            return None;
        }
        cur = ppid;
    }
    None
}

fn locate_err_to_press_outcome(err: StopLocateStatus) -> StopPressOutcome {
    match err {
        StopLocateStatus::Ready => StopPressOutcome::Unavailable,
        StopLocateStatus::NotFound => StopPressOutcome::NotFound,
        StopLocateStatus::Ambiguous => StopPressOutcome::Ambiguous,
        StopLocateStatus::AmbiguousWindow => StopPressOutcome::AmbiguousWindow,
        StopLocateStatus::WindowMismatch => StopPressOutcome::WindowMismatch,
        StopLocateStatus::AxPermissionRequired => StopPressOutcome::AxPermissionRequired,
        StopLocateStatus::Unavailable => StopPressOutcome::Unavailable,
    }
}

/// 统一完成 PID 归属、TCC 授权检查、窗口标题严格对位与目标窗口句柄 retain。
fn locate_target_window(
    pid: i32,
    target_hint: Option<&str>,
) -> Result<(AxApplication, AxElementGuard), StopLocateStatus> {
    if pid <= 0 {
        return Err(StopLocateStatus::Unavailable);
    }
    let app_pid =
        resolve_official_codex_app_pid(pid as u32).ok_or(StopLocateStatus::Unavailable)?;
    if !is_process_trusted() {
        return Err(StopLocateStatus::AxPermissionRequired);
    }
    let app = AxApplication::new(app_pid).ok_or(StopLocateStatus::Unavailable)?;
    let win_elems = unsafe { app.attribute_elements(app.as_element(), "AXWindows") }
        .ok_or(StopLocateStatus::NotFound)?;
    let titles: Vec<WindowTitleEntry> = win_elems
        .iter()
        .map(|&win| WindowTitleEntry {
            title: unsafe { app.attribute_string(win, "AXTitle") }.unwrap_or_default(),
        })
        .collect();
    let win_idx = match evaluate_window_match(&titles, target_hint) {
        WindowMatchDecision::Unique(idx) => idx,
        WindowMatchDecision::NotFound => return Err(StopLocateStatus::NotFound),
        WindowMatchDecision::AmbiguousWindow => return Err(StopLocateStatus::AmbiguousWindow),
        WindowMatchDecision::TitleMismatch => return Err(StopLocateStatus::WindowMismatch),
    };
    let target_win = win_elems.get(win_idx).ok_or(StopLocateStatus::NotFound)?;
    let guarded = unsafe { AxElementGuard::from_owned(retain_element(target_win)) };
    Ok((app, guarded))
}

/// 只读探测目标 Codex 宿主进程窗口内是否存在唯一 Stop 按钮。
pub fn probe_stop_button(pid: i32, target_hint: Option<&str>) -> StopLocateStatus {
    let (app, target_win) = match locate_target_window(pid, target_hint) {
        Ok(pair) => pair,
        Err(status) => return status,
    };
    let matches = unsafe { find_stop_buttons(&app, target_win.get()) };
    match matches.len() {
        0 => StopLocateStatus::NotFound,
        1 => StopLocateStatus::Ready,
        _ => StopLocateStatus::Ambiguous,
    }
}

/// 单次触发唯一 Stop 按钮。仅当窗口唯一且候选按钮恰好 1 个时调用 `AXPress` 一次。
pub fn press_stop_once(pid: i32, target_hint: Option<&str>) -> StopPressOutcome {
    let (app, target_win) = match locate_target_window(pid, target_hint) {
        Ok(pair) => pair,
        Err(status) => return locate_err_to_press_outcome(status),
    };
    let matches = unsafe { find_stop_buttons(&app, target_win.get()) };
    match matches.len() {
        0 => StopPressOutcome::NotFound,
        1 => {
            let guard = &matches[0];
            if unsafe { app.perform_action(guard.get(), "AXPress") } {
                StopPressOutcome::Pressed
            } else {
                StopPressOutcome::PressFailed
            }
        }
        _ => StopPressOutcome::Ambiguous,
    }
}

/// 在哈希分桶表中去重（`O(1)` 均摊，取代 `Vec` 线性扫描的 `O(N^2)`）。
unsafe fn mark_visited(
    visited: &mut HashMap<usize, Vec<AxElementGuard>>,
    raw: AXUIElement,
) -> bool {
    let hash = cf_hash_of(raw);
    let bucket = visited.entry(hash).or_default();
    if bucket.iter().any(|v| cf_equal(v.get(), raw)) {
        return false;
    }
    bucket.push(AxElementGuard::from_owned(retain_element(raw)));
    true
}

/// 单趟合并只读探测：一次 PID 解析、一次窗口标题对位、一次有界 DFS 同时收集 Stop 与 Continue 状态。
pub fn probe_stop_and_continue_buttons(
    pid: i32,
    target_hint: Option<&str>,
) -> (StopLocateStatus, StopLocateStatus) {
    let (app, target_win) = match locate_target_window(pid, target_hint) {
        Ok(pair) => pair,
        Err(status) => return (status, status),
    };
    let (stop_count, desc_continue_count, title_only_continue_count) =
        unsafe { find_stop_and_continue_counts(&app, target_win.get()) };
    let stop_status = match stop_count {
        0 => StopLocateStatus::NotFound,
        1 => StopLocateStatus::Ready,
        _ => StopLocateStatus::Ambiguous,
    };
    let cont_status = evaluate_continue_candidates(desc_continue_count, title_only_continue_count);
    (stop_status, cont_status)
}

unsafe fn find_stop_and_continue_counts(
    app: &AxApplication,
    root: AXUIElement,
) -> (usize, usize, usize) {
    let mut stop_count: usize = 0;
    let mut desc_continue_count: usize = 0;
    let mut title_only_continue_count: usize = 0;
    let mut visited: HashMap<usize, Vec<AxElementGuard>> = HashMap::new();
    let mut stack: Vec<(AxElementGuard, usize)> = Vec::new();
    let mut seen_nodes: usize = 0;

    stack.push((AxElementGuard::from_owned(retain_element(root)), 0));

    while let Some((node, depth)) = stack.pop() {
        if seen_nodes >= MAX_WALK_NODES {
            break;
        }
        seen_nodes += 1;
        let raw = node.get();
        if !mark_visited(&mut visited, raw) {
            continue;
        }

        let role = app.role(raw).unwrap_or_default();
        if role == "AXButton" {
            let enabled = app.attribute_bool(raw, "AXEnabled").unwrap_or(false);
            if enabled {
                let desc = app
                    .attribute_string(raw, "AXDescription")
                    .unwrap_or_default();
                let title = app.attribute_string(raw, "AXTitle").unwrap_or_default();
                let is_stop = is_allowed_stop_label(&desc) || is_allowed_stop_label(&title);
                let cont_desc = is_allowed_continue_label(&desc);
                let cont_title = !cont_desc && is_allowed_continue_label(&title);
                if (is_stop || cont_desc || cont_title)
                    && app.action_names(raw).iter().any(|a| a == "AXPress")
                {
                    if is_stop {
                        stop_count += 1;
                    }
                    if cont_desc {
                        desc_continue_count += 1;
                    } else if cont_title {
                        title_only_continue_count += 1;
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
    (stop_count, desc_continue_count, title_only_continue_count)
}

/// 在给定窗口根内有界 DFS 搜索满足语义白名单的唯一 Stop `AXButton`。
/// 带哈希分桶 `cf_equal` 环保护、最大深度 `MAX_WALK_DEPTH`、最大节点 `MAX_WALK_NODES`。
unsafe fn find_stop_buttons(app: &AxApplication, root: AXUIElement) -> Vec<AxElementGuard> {
    let mut found: Vec<AxElementGuard> = Vec::new();
    let mut visited: HashMap<usize, Vec<AxElementGuard>> = HashMap::new();
    let mut stack: Vec<(AxElementGuard, usize)> = Vec::new();
    let mut seen_nodes: usize = 0;

    stack.push((AxElementGuard::from_owned(retain_element(root)), 0));

    while let Some((node, depth)) = stack.pop() {
        if seen_nodes >= MAX_WALK_NODES {
            break;
        }
        seen_nodes += 1;
        let raw = node.get();
        if !mark_visited(&mut visited, raw) {
            continue;
        }

        let role = app.role(raw).unwrap_or_default();
        if role == "AXButton" {
            let enabled = app.attribute_bool(raw, "AXEnabled").unwrap_or(false);
            if enabled {
                let desc = app
                    .attribute_string(raw, "AXDescription")
                    .unwrap_or_default();
                let title = app.attribute_string(raw, "AXTitle").unwrap_or_default();
                let matched_label = is_allowed_stop_label(&desc) || is_allowed_stop_label(&title);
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

/// 只读探测目标 Codex 宿主进程窗口内是否存在唯一 Continue 按钮。
pub fn probe_continue_button(pid: i32, target_hint: Option<&str>) -> StopLocateStatus {
    let (app, target_win) = match locate_target_window(pid, target_hint) {
        Ok(pair) => pair,
        Err(status) => return status,
    };
    let (desc_matches, title_only_matches) =
        unsafe { find_continue_buttons(&app, target_win.get()) };
    evaluate_continue_candidates(desc_matches.len(), title_only_matches.len())
}

/// 单次触发唯一 Continue 按钮。优先锁定 `AXDescription` 命中的右下角圆形播放键，绝不重试。
pub fn press_continue_once(pid: i32, target_hint: Option<&str>) -> StopPressOutcome {
    let (app, target_win) = match locate_target_window(pid, target_hint) {
        Ok(pair) => pair,
        Err(status) => return locate_err_to_press_outcome(status),
    };
    let (desc_matches, title_only_matches) =
        unsafe { find_continue_buttons(&app, target_win.get()) };
    let target = match evaluate_continue_candidates(desc_matches.len(), title_only_matches.len()) {
        StopLocateStatus::Ready => {
            if desc_matches.len() == 1 {
                &desc_matches[0]
            } else {
                &title_only_matches[0]
            }
        }
        other => return locate_err_to_press_outcome(other),
    };
    if unsafe { app.perform_action(target.get(), "AXPress") } {
        StopPressOutcome::Pressed
    } else {
        StopPressOutcome::PressFailed
    }
}

/// 在给定窗口根内有界 DFS 搜索满足语义白名单的 Continue `AXButton`，
/// 分开记录 `AXDescription` 命中与仅 `AXTitle` 命中以消除暂停条与右下角播放键的同名歧义。
unsafe fn find_continue_buttons(
    app: &AxApplication,
    root: AXUIElement,
) -> (Vec<AxElementGuard>, Vec<AxElementGuard>) {
    let mut desc_matches: Vec<AxElementGuard> = Vec::new();
    let mut title_only_matches: Vec<AxElementGuard> = Vec::new();
    let mut visited: HashMap<usize, Vec<AxElementGuard>> = HashMap::new();
    let mut stack: Vec<(AxElementGuard, usize)> = Vec::new();
    let mut seen_nodes: usize = 0;

    stack.push((AxElementGuard::from_owned(retain_element(root)), 0));

    while let Some((node, depth)) = stack.pop() {
        if seen_nodes >= MAX_WALK_NODES {
            break;
        }
        seen_nodes += 1;
        let raw = node.get();
        if !mark_visited(&mut visited, raw) {
            continue;
        }

        let role = app.role(raw).unwrap_or_default();
        if role == "AXButton" {
            let enabled = app.attribute_bool(raw, "AXEnabled").unwrap_or(false);
            if enabled {
                let desc = app
                    .attribute_string(raw, "AXDescription")
                    .unwrap_or_default();
                let title = app.attribute_string(raw, "AXTitle").unwrap_or_default();
                let desc_hit = is_allowed_continue_label(&desc);
                let title_hit = !desc_hit && is_allowed_continue_label(&title);
                if (desc_hit || title_hit) && app.action_names(raw).iter().any(|a| a == "AXPress") {
                    let guarded = AxElementGuard::from_owned(retain_element(raw));
                    if desc_hit {
                        desc_matches.push(guarded);
                        if desc_matches.len() >= 2 {
                            return (desc_matches, title_only_matches);
                        }
                    } else {
                        title_only_matches.push(guarded);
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
    (desc_matches, title_only_matches)
}
