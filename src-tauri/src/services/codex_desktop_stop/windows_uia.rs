//! Windows UIA 极窄 Stop 按钮定位与单次 Invoke（任务 11-B）。
//!
//! 零新依赖：复用 `windows 0.62` 的 `Win32_UI_Accessibility` / `Com` / `WindowsAndMessaging`
//! 原语（与 `services/codex_question_skip/windows.rs` 同口径）：
//! - `CoInitializeEx(COINIT_MULTITHREADED)` RAII 守卫
//! - `EnumWindows` + `IsWindow` + `GetWindowThreadProcessId` + `GetProcessTimes` + `GetPackageFullName`
//! - 仅读 `ControlType` (`UIA_ButtonControlTypeId`)、`IsEnabled`、`Name`、`AutomationId`
//! - 唯一命中后最多执行一次 `IUIAutomationInvokePattern::Invoke()`。

#![cfg(windows)]

use std::collections::HashSet;

use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, WIN32_ERROR};
use windows::Win32::Storage::Packaging::Appx::GetPackageFullName;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::{
    SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayGetVartype,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VT_I4;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    UIA_ButtonControlTypeId, UIA_InvokePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
};

use super::{
    evaluate_window_match, is_allowed_stop_label, StopLocateStatus, StopPressOutcome,
    WindowMatchDecision, WindowTitleEntry, MAX_WALK_DEPTH, MAX_WALK_NODES,
};

struct ComApartment {
    uninit: bool,
}

impl ComApartment {
    fn init_mta() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Some(Self { uninit: true })
        } else {
            // RPC_E_CHANGED_MODE (0x80010106)：当前线程已在另一公寓初始化，仍可尝试创建 UIA。
            if hr.0 == -2147417850 {
                Some(Self { uninit: false })
            } else {
                None
            }
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// 核验目标进程是否仍存活且归属官方 Codex Desktop MSIX 包家族。
fn verify_process_identity(pid: u32) -> bool {
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let mut create = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let times_ok = unsafe {
        GetProcessTimes(handle, &mut create, &mut exit, &mut kernel, &mut user).is_ok()
    };
    let mut len: u32 = 256;
    let mut buf = vec![0u16; len as usize];
    let pkg_rc = unsafe { GetPackageFullName(handle, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !times_ok || pkg_rc != WIN32_ERROR(0) {
        return false;
    }
    let nul_end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let pkg_name = String::from_utf16_lossy(&buf[..nul_end]);
    pkg_name.starts_with("OpenAI.Codex_") && pkg_name.ends_with("_2p2nqsd0c76g0")
}

/// 读取节点完整 UIA RuntimeId（用于环保护与去重，防止重复节点误报 Ambiguous）。
fn read_runtime_id(node: &IUIAutomationElement) -> Option<Vec<i32>> {
    let psa = unsafe { node.GetRuntimeId() }.ok()?;
    if psa.is_null() {
        return None;
    }
    let out = unsafe {
        let dim = SafeArrayGetDim(psa);
        let vt = SafeArrayGetVartype(psa).ok();
        let out = if dim == 1 && vt == Some(VT_I4) {
            let lb = SafeArrayGetLBound(psa, 1).ok();
            let ub = SafeArrayGetUBound(psa, 1).ok();
            match (lb, ub) {
                (Some(l), Some(u)) if u >= l && (u - l) < 64 => {
                    let mut ids = Vec::with_capacity((u - l + 1) as usize);
                    let mut ok = true;
                    for i in l..=u {
                        let mut val: i32 = 0;
                        if SafeArrayGetElement(psa, &i, &mut val as *mut i32 as *mut _).is_ok() {
                            ids.push(val);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    ok.then_some(ids)
                }
                _ => None,
            }
        } else {
            None
        };
        let _ = SafeArrayDestroy(psa);
        out
    };
    out
}

struct EnumCtx {
    target_pid: u32,
    windows: Vec<(HWND, WindowTitleEntry)>,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    if !IsWindow(Some(hwnd)).as_bool() {
        return true.into();
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != ctx.target_pid {
        return true.into();
    }
    let title_len = GetWindowTextLengthW(hwnd);
    let title = if title_len > 0 {
        let mut buf = vec![0u16; (title_len + 1) as usize];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    } else {
        String::new()
    };
    ctx.windows.push((hwnd, WindowTitleEntry { title }));
    true.into()
}

fn find_target_hwnd(pid: u32, target_hint: Option<&str>) -> Result<HWND, StopLocateStatus> {
    if !verify_process_identity(pid) {
        return Err(StopLocateStatus::Unavailable);
    }
    let mut ctx = EnumCtx {
        target_pid: pid,
        windows: Vec::new(),
    };
    let _ = unsafe { EnumWindows(Some(enum_windows_cb), LPARAM(&mut ctx as *mut EnumCtx as isize)) };
    let titles: Vec<WindowTitleEntry> = ctx.windows.iter().map(|(_, t)| t.clone()).collect();
    match evaluate_window_match(&titles, target_hint) {
        WindowMatchDecision::Unique(idx) => Ok(ctx.windows[idx].0),
        WindowMatchDecision::NotFound => Err(StopLocateStatus::NotFound),
        WindowMatchDecision::AmbiguousWindow => Err(StopLocateStatus::AmbiguousWindow),
    }
}

fn find_stop_buttons(
    uia: &IUIAutomation,
    root: &IUIAutomationElement,
) -> Vec<IUIAutomationElement> {
    let Ok(walker) = (unsafe { uia.RawViewWalker() }) else {
        return Vec::new();
    };
    let mut found: Vec<IUIAutomationElement> = Vec::new();
    let mut visited_ids: HashSet<Vec<i32>> = HashSet::new();
    let mut stack: Vec<(IUIAutomationElement, usize)> = vec![(root.clone(), 0)];
    let mut seen: usize = 0;

    while let Some((node, depth)) = stack.pop() {
        if seen >= MAX_WALK_NODES {
            break;
        }
        seen += 1;

        if let Some(rid) = read_runtime_id(&node) {
            if !visited_ids.insert(rid) {
                continue;
            }
        }

        let ctrl_type = unsafe { node.CurrentControlType() }.ok();
        if ctrl_type == Some(UIA_ButtonControlTypeId) {
            let enabled = unsafe { node.CurrentIsEnabled() }
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if enabled {
                let name = unsafe { node.CurrentName() }
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let auto_id = unsafe { node.CurrentAutomationId() }
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if is_allowed_stop_label(&name) || is_allowed_stop_label(&auto_id) {
                    if let Ok(pat) = unsafe { node.GetCurrentPattern(UIA_InvokePatternId) } {
                        if pat.cast::<IUIAutomationInvokePattern>().is_ok() {
                            found.push(node.clone());
                            if found.len() >= 2 {
                                return found;
                            }
                        }
                    }
                }
            }
        }

        if depth >= MAX_WALK_DEPTH {
            continue;
        }
        if let Ok(mut child) = unsafe { walker.GetFirstChildElement(&node) } {
            loop {
                stack.push((child.clone(), depth + 1));
                match unsafe { walker.GetNextSiblingElement(&child) } {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
    }
    found
}

/// 只读探测目标 Codex 宿主进程窗口内是否存在唯一 Stop 按钮。
pub fn probe_stop_button(pid: i32, target_hint: Option<&str>) -> StopLocateStatus {
    if pid <= 0 {
        return StopLocateStatus::Unavailable;
    }
    let hwnd = match find_target_hwnd(pid as u32, target_hint) {
        Ok(h) => h,
        Err(status) => return status,
    };
    let Some(_com) = ComApartment::init_mta() else {
        return StopLocateStatus::Unavailable;
    };
    let Ok(uia): Result<IUIAutomation, _> =
        (unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) })
    else {
        return StopLocateStatus::Unavailable;
    };
    let Ok(root) = (unsafe { uia.ElementFromHandle(hwnd) }) else {
        return StopLocateStatus::NotFound;
    };
    let found = find_stop_buttons(&uia, &root);
    match found.len() {
        0 => StopLocateStatus::NotFound,
        1 => StopLocateStatus::Ready,
        _ => StopLocateStatus::Ambiguous,
    }
}

/// 单次调用唯一 Stop 按钮的 `InvokePattern::Invoke()`。绝不重试。
pub fn invoke_stop_once(pid: i32, target_hint: Option<&str>) -> StopPressOutcome {
    if pid <= 0 {
        return StopPressOutcome::Unavailable;
    }
    let hwnd = match find_target_hwnd(pid as u32, target_hint) {
        Ok(h) => h,
        Err(StopLocateStatus::NotFound) => return StopPressOutcome::NotFound,
        Err(StopLocateStatus::AmbiguousWindow) => return StopPressOutcome::AmbiguousWindow,
        Err(StopLocateStatus::AxPermissionRequired) => {
            return StopPressOutcome::AxPermissionRequired
        }
        Err(_) => return StopPressOutcome::Unavailable,
    };
    let Some(_com) = ComApartment::init_mta() else {
        return StopPressOutcome::Unavailable;
    };
    let Ok(uia): Result<IUIAutomation, _> =
        (unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) })
    else {
        return StopPressOutcome::Unavailable;
    };
    let Ok(root) = (unsafe { uia.ElementFromHandle(hwnd) }) else {
        return StopPressOutcome::NotFound;
    };
    let found = find_stop_buttons(&uia, &root);
    match found.len() {
        0 => StopPressOutcome::NotFound,
        1 => {
            let Ok(pat) = (unsafe { found[0].GetCurrentPattern(UIA_InvokePatternId) }) else {
                return StopPressOutcome::PressFailed;
            };
            let Ok(invoke) = pat.cast::<IUIAutomationInvokePattern>() else {
                return StopPressOutcome::PressFailed;
            };
            if unsafe { invoke.Invoke() }.is_ok() {
                StopPressOutcome::Pressed
            } else {
                StopPressOutcome::PressFailed
            }
        }
        _ => StopPressOutcome::Ambiguous,
    }
}
