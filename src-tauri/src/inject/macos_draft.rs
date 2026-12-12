//! 已核验的 Terminal.app 进程专用 Unicode 草稿事件，不发回车、不使用剪贴板。
use std::ffi::c_void;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventKeyboardSetUnicodeString(event: *mut c_void, length: usize, value: *const u16);
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPostToPid(pid: libc::pid_t, event: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(value: *const c_void);
}

pub(crate) fn can_post() -> bool {
    // 仅核对现有权限，不触发系统授权弹窗。
    unsafe { CGPreflightPostEventAccess() }
}

struct KeyEvent(*mut c_void);
impl Drop for KeyEvent {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

fn make_text_event(down: bool, units: &[u16]) -> Option<KeyEvent> {
    let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 0, down) };
    if event.is_null() {
        return None;
    }
    unsafe {
        CGEventSetFlags(event, 0);
        CGEventKeyboardSetUnicodeString(event, units.len(), units.as_ptr());
    }
    Some(KeyEvent(event))
}

/// 调用方必须持有 GUI 锁并刚刚核对目标 tab 和编辑器。先准备好两拍再投递。
/// 系统没有送达回执；一旦投递，调用方必须读回内容，失败时不得重投。
pub(crate) fn post_draft(pid: libc::pid_t, text: &str) -> Result<(), String> {
    if pid <= 0 || text.is_empty() || text.chars().any(char::is_control) || !can_post() {
        return Err("INJECT_ZERO_WRITE: terminal_input_required".to_string());
    }
    let units: Vec<_> = text.encode_utf16().collect();
    let down = make_text_event(true, &units)
        .ok_or_else(|| "INJECT_ZERO_WRITE: terminal_input_required".to_string())?;
    let up = make_text_event(false, &units)
        .ok_or_else(|| "INJECT_ZERO_WRITE: terminal_input_required".to_string())?;
    unsafe {
        CGEventPostToPid(pid, down.0);
        CGEventPostToPid(pid, up.0);
    }
    Ok(())
}
