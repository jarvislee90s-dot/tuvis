//! 执行前一次性本机连接。普通监听、安装、授权、回合和跨设备消费均由上层负责。
//! 本模块在开发桌面与独立程序间共享，二者都不接受外部传入的端点或身份。
#![allow(dead_code)] // 两个入口各自只用协议的一侧。
use std::path::Path;

pub(crate) fn helper_command(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    #[cfg(windows)]
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let path = Path::new(raw);
    if !path.is_absolute()
        || !raw.ends_with(&format!(
            "tuvis-agy-approval{}",
            std::env::consts::EXE_SUFFIX
        ))
        || path.file_stem()? != "tuvis-agy-approval"
        || raw
            .chars()
            .any(|ch| ch.is_control() || "'\"!%$&;`|<>^".contains(ch))
        || raw
            .split(std::path::MAIN_SEPARATOR)
            .any(|s| matches!(s, "." | ".."))
    {
        return None;
    }
    #[cfg(windows)]
    {
        if !raw.as_bytes()[0].is_ascii_alphabetic()
            || raw.get(1..3)? != ":\\"
            || raw[3..].contains([':', '/'])
            || raw.contains("\\\\")
            || raw.split('\\').any(|s| s.ends_with([' ', '.']))
        {
            return None;
        }
        Some(format!("\"{raw}\""))
    }
    #[cfg(not(windows))]
    {
        (!raw.contains("//") && !raw.contains('\\')).then(|| format!("'{raw}'"))
    }
}

#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
#[path = "approval_bridge/protocol.rs"]
mod protocol;
#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
#[allow(unused_imports)]
pub(crate) use protocol::{run_helper, Decision, Delivery, Listener, Pending, Proof};
