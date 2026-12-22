//! 仅辨认候选窗口。启动参数不证明会话归属，也不授予操作资格。
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Launch {
    Default,
    Shared,
    Independent,
    AgentView,
    Other,
}

pub(crate) fn classify(args: &[String]) -> Launch {
    use Launch::*;
    let mut kind = Default;
    let mut remote_control = false;
    let mut resume = false;
    let mut project = false;
    let mut view = false;
    let mut search = false;
    let mut needs_you = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if view {
            match arg.as_str() {
                "--needs-you" if !needs_you => needs_you = true,
                s if !search && !s.is_empty() && !s.starts_with('-') => search = true,
                _ => return Other,
            }
            continue;
        }
        let (key, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        if super::CLI_VALUE_FLAGS.contains(&key) {
            let Some(value) = inline
                .or_else(|| it.next().map(String::as_str))
                .filter(|v| !v.is_empty())
            else {
                return Other;
            };
            match key {
                "--conversation" | "--resume" | "-r" if !resume => resume = true,
                "--conversation" | "--resume" | "-r" => return Other,
                "--project" if !project => project = true,
                "--project" => return Other,
                "--mode" if !matches!(value, "accept-edits" | "auto" | "plan") => return Other,
                "--effort"
                    if !matches!(value, "none" | "low" | "medium" | "high" | "xhigh" | "max") =>
                {
                    return Other
                }
                _ => {}
            }
            continue;
        }
        match arg.as_str() {
            "--server" if kind == Default => kind = Shared,
            "--no-server" if kind == Default => kind = Independent,
            "-c" | "--continue" if !resume => resume = true,
            "--new-project" if !project => project = true,
            "--remote-control" => remote_control = true,
            "--sandbox" | "--dangerously-skip-permissions" => {}
            "agentview" => view = true,
            sub if super::SHORT_LIVED_CLI_SUBCOMMANDS.contains(&sub) => return Other,
            _ => return Other,
        }
    }
    if remote_control && kind == Shared {
        Other
    } else if view && kind != Independent {
        AgentView
    } else {
        kind
    }
}

// 与 sysinfo 快照使用同一秒级时间单位。只供扫描排除，不可用作写入身份。
type Generation = (u32, Option<u64>);
static DELIVERIES: LazyLock<Mutex<HashMap<Generation, usize>>> = LazyLock::new(Default::default);

pub(crate) fn is_delivery(pid: u32, started: u64) -> bool {
    let entries = DELIVERIES.lock().unwrap_or_else(|e| e.into_inner());
    entries.contains_key(&(pid, Some(started))) || entries.contains_key(&(pid, None))
}

#[must_use]
pub(crate) struct DeliveryGuard(Option<Generation>);

pub(crate) fn register_delivery(pid: u32, started: u64) -> DeliveryGuard {
    let key = (pid, Some(started));
    *DELIVERIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_default() += 1;
    DeliveryGuard(Some(key))
}

fn remove(entries: &mut HashMap<Generation, usize>, key: Generation) {
    if let Some(count) = entries.get_mut(&key) {
        *count -= 1;
        if *count == 0 {
            entries.remove(&key);
        }
    }
}

impl DeliveryGuard {
    /// 仅未回收的自有 Child 可以按 PID 临时排除。回收和登记清除在同一把扫描锁内。
    #[cfg(target_os = "macos")]
    pub(crate) fn poll_child(&mut self, child: &mut std::process::Child) -> std::io::Result<bool> {
        let Some(key) = self.0 else { return Ok(true) };
        let mut entries = DELIVERIES.lock().unwrap_or_else(|e| e.into_inner());
        match child.try_wait() {
            Ok(None) => {
                if key.1.is_none() {
                    use crate::monitor::hook_listener::view;
                    if let Some(info) = view::process(key.0) {
                        remove(&mut entries, key);
                        let exact = (key.0, Some(view::seconds(info.born)));
                        *entries.entry(exact).or_default() += 1;
                        self.0 = Some(exact);
                    }
                }
                Ok(false)
            }
            Err(e) if e.raw_os_error() != Some(libc::ECHILD) => Err(e),
            _ => {
                remove(&mut entries, key);
                self.0 = None;
                Ok(true)
            }
        }
    }
}
impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        if let Some(key) = self.0.take() {
            remove(
                &mut DELIVERIES.lock().unwrap_or_else(|e| e.into_inner()),
                key,
            )
        }
    }
}

/// 启动至取得出生时刻之间，扫描器不能提前把自有客户端列为原窗。
pub(crate) fn spawn_delivery<T, E>(
    spawn: impl FnOnce() -> Result<(T, u32, Option<u64>), E>,
) -> Result<(T, DeliveryGuard), E> {
    let mut entries = DELIVERIES.lock().unwrap_or_else(|e| e.into_inner());
    let (child, pid, started) = spawn()?;
    let key = (pid, started);
    *entries.entry(key).or_default() += 1;
    Ok((child, DeliveryGuard(Some(key))))
}
