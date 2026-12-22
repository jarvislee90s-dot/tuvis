//! 模式切换规则：仅允许原工具列出的安全可选模式，严禁借切模式顺带扩权。

const UNSAFE_NORMALIZED: &[&str] = &[
    "auto",
    "yolo",
    "acceptedits",
    "bypasspermissions",
    "fullauto",
    "dangerouslyskippermissions",
    "dangerous",
    "alwaysallow",
    "unrestricted",
    "allowall",
];

fn normalize_mode(mode: &str) -> String {
    mode.trim()
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 判断模式枚举值是否为安全非扩权模式。
pub(crate) fn is_safe_mode_option(mode: &str) -> bool {
    let trimmed = mode.trim();
    if trimmed.is_empty() || trimmed.len() > 64 || trimmed.contains('\0') {
        return false;
    }
    if trimmed.starts_with('/') {
        return false;
    }
    let normalized = normalize_mode(trimmed);
    !normalized.is_empty() && !UNSAFE_NORMALIZED.contains(&normalized.as_str())
}

/// 核对空闲态、修订一致、非空、安全枚举且在当前可选列表内。
pub(crate) fn mode_allowed(
    idle: bool,
    expected: &str,
    actual: &str,
    options: &[String],
    chosen: &str,
) -> bool {
    idle && !expected.is_empty()
        && expected == actual
        && !chosen.is_empty()
        && is_safe_mode_option(chosen)
        && options.iter().any(|v| v == chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_p4_t25_mode() {
        let options = vec!["normal".into(), "plan".into()];
        assert!(mode_allowed(true, "v1", "v1", &options, "plan"));
        assert!(!mode_allowed(true, "v1", "v2", &options, "plan"));
        assert!(!mode_allowed(false, "v1", "v1", &options, "normal"));
        assert!(!mode_allowed(true, "v1", "v1", &options, "auto"));
    }

    #[test]
    fn agy_p4_t25_rejects_privilege_escalation_modes() {
        for bad in [
            "auto",
            "AUTO",
            "yolo",
            "accept-edits",
            "accept_edits",
            "bypass-permissions",
            "full-auto",
            "dangerously-skip-permissions",
            "always-allow",
            "allow-all",
            "/plan",
        ] {
            assert!(!is_safe_mode_option(bad), "should reject {bad}");
            let opts = vec![bad.to_string(), "plan".to_string()];
            assert!(!mode_allowed(true, "v1", "v1", &opts, bad));
        }
        assert!(is_safe_mode_option("plan"));
        assert!(is_safe_mode_option("normal"));
    }
}
