//! 底层注入的**投递事实**分类（跨平台，纯函数；供 Windows 写路径与批量回执共用）。
//!
//! 语义（round 17）：
//! - 只有**显式零写证据**才可判「确定零写」：累计 `sent == 0` **且**错误为 122
//!   （缓冲满，语义上未消费任何事件）；
//! - 其余情形——包括已写过事件后的任何失败、以及首次写入的非 122 直接失败——
//!   都**无法证明未写入**，一律归「可能已投递」，必须先核对终端、禁止盲重发；
//! - 某次尝试返回 `Ok(0)` / 122 只说明**本次**零写，绝不能覆盖此前累计的已写事实。

/// 确定零写前缀（可重试）。
pub(crate) const ERR_ZERO_WRITE: &str = "INJECT_ZERO_WRITE:";
/// 可能已投递前缀（禁止盲重发，须先核对终端）。
pub(crate) const ERR_POSSIBLY_DELIVERED: &str = "INJECT_POSSIBLY_DELIVERED:";

/// 普通写后失败（drain / 采样 / 超时 / 续写）按**累计** `sent` 分类。
pub(crate) fn classify_write_error(sent: usize, message: String) -> String {
    if sent == 0 {
        format!("{ERR_ZERO_WRITE}{message}")
    } else {
        format!("{ERR_POSSIBLY_DELIVERED}{message}")
    }
}

/// `WriteConsoleInputW` **直接返回错误**时的分类：仅「累计 0 且 122」可判零写，
/// 其余（尤其首次非 122 错误）保守判可能已投递。
pub(crate) fn classify_direct_write_error(
    sent: usize,
    insufficient_buffer: bool,
    message: String,
) -> String {
    if sent == 0 && insufficient_buffer {
        format!("{ERR_ZERO_WRITE}{message}")
    } else {
        format!("{ERR_POSSIBLY_DELIVERED}{message}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 反例①：先写过事件、随后 `Ok(0)`/122 重试采样失败 → 必须「可能已投递」。
    #[test]
    fn retry_zero_write_does_not_erase_prior_written_fact() {
        let msg = classify_write_error(1, "sample failed".to_string());
        assert!(msg.starts_with(ERR_POSSIBLY_DELIVERED), "{msg}");
        let msg = classify_write_error(0, "sample failed".to_string());
        assert!(msg.starts_with(ERR_ZERO_WRITE), "{msg}");
    }

    /// 反例②：首次 FFI 非 122 直接失败不能判零写；显式 0+122 才可判零写。
    #[test]
    fn first_non_122_direct_error_is_possibly_delivered() {
        let msg = classify_direct_write_error(0, false, "WriteConsoleInput 失败（0x57）".into());
        assert!(msg.starts_with(ERR_POSSIBLY_DELIVERED), "{msg}");
        let msg = classify_direct_write_error(0, true, "122".into());
        assert!(msg.starts_with(ERR_ZERO_WRITE), "{msg}");
        let msg = classify_direct_write_error(3, true, "122".into());
        assert!(msg.starts_with(ERR_POSSIBLY_DELIVERED), "{msg}");
    }
}
