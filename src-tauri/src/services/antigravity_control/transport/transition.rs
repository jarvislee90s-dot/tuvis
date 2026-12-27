//! 工具切换可能跨多个慢文件操作。只在进出边界短暂持有创建门，期间拒绝新授权。
use crate::remote::antigravity_control::runtime::advance_dev_grant;
use std::sync::atomic::{AtomicUsize, Ordering};
static CHANGES: AtomicUsize = AtomicUsize::new(0);
#[must_use]
pub(crate) struct ToolChange(());
pub(crate) fn tool_changing() -> bool {
    CHANGES.load(Ordering::Acquire) != 0
}
pub(crate) fn begin_tool_change() -> ToolChange {
    let _gate = super::lock_launch_gate();
    CHANGES.fetch_add(1, Ordering::AcqRel);
    advance_dev_grant();
    ToolChange(())
}
impl Drop for ToolChange {
    fn drop(&mut self) {
        let _gate = super::lock_launch_gate();
        advance_dev_grant();
        CHANGES.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[test]
fn agy_r6_t13_04_parent_restart_tool_change() {
    use crate::remote::antigravity_control::runtime::dev_grant_epoch;
    let _lock = super::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let old = dev_grant_epoch();
    let outer = begin_tool_change();
    let inner = begin_tool_change();
    assert!(tool_changing() && dev_grant_epoch() != old);
    drop(outer);
    assert!(tool_changing());
    let during = dev_grant_epoch();
    drop(inner);
    assert!(!tool_changing());
    assert_ne!(dev_grant_epoch(), during);
    let aborted = || -> Result<(), ()> {
        let _hold = begin_tool_change();
        Err(())
    };
    assert!(aborted().is_err());
    assert!(!tool_changing());
}
