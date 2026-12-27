// Antigravity P2 监控子模块入口。
// 包含：
// - `statusline`: CLI `statusLine` 观察通道（S11）
// - `discovery`: 双根摘要库、L2/L3 轻量 transcript 扫描、父子聚合与崩溃恢复（S01、S02、S09）
// - `status`: 组合三色灯判态引擎与 P0-B 反例回放（S05–S09）

pub(crate) mod current;
pub mod discovery;
pub(crate) mod legacy_events;
pub mod status;
pub mod statusline;
pub(crate) mod summary;

pub mod transcript;
pub(crate) mod wire;

/// 卡片身份必须同时锁定形态、启动时间和 PID，同秒启动的不同进程不能互借读取资格。
pub(crate) fn parse_session_id(sid: &str) -> Option<(crate::session::ProcessForm, u64, u32, &str)> {
    use crate::session::ProcessForm;
    let mut parts = sid.strip_prefix("agy:")?.split(':');
    let form = match parts.next()? {
        "app" => ProcessForm::App,
        "cli" => ProcessForm::Cli,
        _ => return None,
    };
    let start = parts.next()?;
    let generation = start.parse::<u64>().ok()?;
    let raw_pid = parts.next()?;
    let pid = raw_pid.parse::<u32>().ok()?;
    let root = parts.next()?;
    (generation > 0
        && generation <= i64::MAX as u64
        && start == generation.to_string()
        && pid != 0
        && raw_pid == pid.to_string()
        && parts.next().is_none()
        && super::hook_listener::session_id_allowed(root))
    .then_some((form, generation, pid, root))
}
