//! 仅辨认候选窗口。启动参数不证明会话归属，也不授予操作资格。
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Launch {
    Default,
    Shared,
    DeliveryShape,
    Independent,
    // 只参与同根竞争，不继承默认共享档位。模型类别只作未连接诊断。
    Settings { model: bool, magpie: bool },
    AgentView,
    Other,
}

pub(crate) fn classify(args: &[String]) -> Launch {
    classify_inner(args, false, false)
}

// 仅辨认完整的单次文件参数，不解析配置、不按参数访问路径、不保存参数原文。
fn settings_host(args: &[String]) -> Option<Launch> {
    let mut settings = None;
    let mut model = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let (key, value) = match arg.split_once('=') {
            Some(pair) => pair,
            None => (arg.as_str(), it.next()?.as_str()),
        };
        if value.trim().is_empty() || value.starts_with('-') || value.chars().any(char::is_control)
        {
            return None;
        }
        match key {
            "--settings" if settings.is_none() && !value.trim_start().starts_with(['{', '[']) => {
                settings = Some(
                    value.rsplit(std::path::is_separator).next() == Some("magpie-settings.json"),
                );
            }
            "--model" if model.is_none() => {
                model = Some(value.strip_prefix("magpie/").is_some_and(|name| {
                    !name.is_empty() && !name.chars().any(char::is_whitespace)
                }));
            }
            _ => return None,
        }
    }
    Some(Launch::Settings {
        model: model.is_some(),
        magpie: settings? && model == Some(true),
    })
}

fn classify_inner(args: &[String], for_control: bool, multi_on_start: bool) -> Launch {
    use Launch::*;
    let mut overrides = false;
    let mut kind = Default;
    let mut remote_control = false;
    let mut resume = false;
    let mut project = false;
    let mut view = false;
    let mut search = false;
    let mut needs_you = false;
    let mut server_count = 0usize;
    let mut conversation_count = 0usize;
    let mut prompt_count = 0usize;
    let mut prompt_seen = 0usize;
    let mut interactive = false;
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
            if matches!(key, "--config" | "--profile" | "--settings") {
                overrides = true;
            }
            if key == "--conversation" {
                // 值本身若是纯 `--server` 等 flag 字面量，说明参数形态异常，不计合法 conversation。
                if value != "--server" {
                    conversation_count += 1;
                }
            }
            interactive |= matches!(key, "-i" | "--prompt-interactive");
            if key == "--prompt-interactive" {
                // 顶层出现次数独立累计（重复 prompt 必判 Other）；值是否合法单独校验。
                prompt_seen += 1;
                // 等号形式（生产 `cli_args` 固定形态 `--prompt-interactive=<正文>`）正文任意自由；
                // 独立参数形式若紧跟纯 flag 字面量（如 `--prompt-interactive`）不计有效值。
                let literal_flag = inline.is_none()
                    && ["--server", "--prompt-interactive"].iter().any(|f| {
                        value == *f || value.strip_prefix(f).is_some_and(|r| r.starts_with('='))
                    });
                if !literal_flag {
                    prompt_count += 1;
                }
            }
            // 其它 flag 的值即使等于 "--server" 也只属于已消费值，不参与顶层投递形态判定。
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
            "--server" => {
                server_count += 1;
                if kind == Default {
                    kind = Shared;
                } else {
                    // 与 --no-server 冲突或重复 --server 保持原有 Other 语义。
                    return Other;
                }
            }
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
    // 固定投递形态：顶层 `--server`、`--conversation` 与 `--prompt-interactive` 三者各出现一次。
    // 只匹配 flag 位，不把正文或别的 flag 值当 flag 解析；argv 不证明当前根或所有权。
    if !remote_control
        && !view
        && kind == Shared
        && server_count == 1
        && conversation_count == 1
        && prompt_seen == 1
        && prompt_count == 1
    {
        return DeliveryShape;
    }
    // 用户自定义配置保留发现和阅读能力，不能借默认根或默认共享档位授权。
    // 固定投递形态的 --settings 由临时端登记和上面的专门解析约束。
    if for_control && overrides {
        return settings_host(args).unwrap_or(Other);
    }
    if prompt_seen > 1 || prompt_count > 1 {
        return Other;
    }
    // 显式 agentview 优先。默认多会话设置只作写资格否决，不能倒推旧窗口当时的真实启动形态。
    if multi_on_start
        && !resume
        && !interactive
        && !remote_control
        && !view
        && matches!(kind, Default | Shared)
    {
        return Other;
    }
    if remote_control && kind == Shared {
        Other
    } else if view && kind != Independent {
        AgentView
    } else {
        kind
    }
}

/// 同一次系统进程刷新拿到的代际与投递形态证据（避免按裸 PID 分开查询导致代际错配）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeliveryKind {
    /// 确认不是投递形态（同代活进程，argv 已读到且不含投递三要素，或普通手开续接形态）。
    NonDelivery,
    /// 确认为投递形态（内存登记命中，或同代 argv 命中固定投递三要素）。
    Delivery,
    /// 无法核实（进程不存在、已退出、代际不符、argv 读不到）——调用方须保守拒绝。
    Unverifiable,
}

/// 单次查询活进程 `pid`，在同一次进程快照内核 `born` 代际与 argv 投递形态。
/// `born` 使用 `view::process` 的微秒/FILETIME 原始刻度；若调用方只有秒级 generation 也可传 `expected_seconds`。
/// 绑定到扫描快照代际的投递判定：先核对当前精确出生时刻与扫描秒级代际一致，
/// 再以同一精确出生查询 argv 投递形态，避免裸 PID 跨代际误判。
pub(crate) fn delivery_kind_for_generation(pid: u32, generation_secs: u64) -> DeliveryKind {
    if generation_secs == 0 || is_delivery(pid, generation_secs) {
        return DeliveryKind::Delivery;
    }
    let Some(p) = view::process(pid) else {
        return DeliveryKind::Unverifiable;
    };
    if view::seconds(p.born) != generation_secs {
        return DeliveryKind::Unverifiable;
    }
    delivery_kind_for(pid, Some(p.born))
}

pub(crate) fn delivery_kind_for(pid: u32, expected_born: Option<u64>) -> DeliveryKind {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
    );
    let Some(proc) = sys.process(sysinfo::Pid::from_u32(pid)) else {
        return DeliveryKind::Unverifiable;
    };
    let started_sec = proc.start_time();
    let born_ns = view::process(pid).map(|p| p.born);
    if let Some(expected) = expected_born {
        // 精确出生时刻严格相等，不用秒级相等掩盖同秒重启。
        if born_ns != Some(expected) {
            return DeliveryKind::Unverifiable;
        }
    } else if born_ns.is_none() {
        return DeliveryKind::Unverifiable;
    }
    let exact_born = born_ns.unwrap_or_default();
    if is_delivery(pid, started_sec)
        || is_delivery(pid, view::seconds(exact_born))
        || (expected_born.is_some() && is_delivery(pid, expected_born.unwrap_or(0)))
    {
        return DeliveryKind::Delivery;
    }
    let raw: Vec<String> = proc
        .cmd()
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    // macOS/Linux argv 可能为空（如进程正在 exec 或系统限制）——不把空 argv 当作非 D。
    if raw.is_empty() {
        return DeliveryKind::Unverifiable;
    }
    let args: Vec<String> = raw[1..].to_vec();
    if classify(&args) == Launch::DeliveryShape {
        DeliveryKind::Delivery
    } else {
        DeliveryKind::NonDelivery
    }
}

use crate::monitor::hook_listener::view;

// 扫描可按秒排除或识别尚未取到出生的自有子进程。证明同根唯一必须命中精确登记。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Birth {
    Pending,
    #[cfg(any(
        test,
        all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")
    ))]
    Seconds(u64),
    Exact(u64),
}
type Generation = (u32, Birth);
static DELIVERIES: LazyLock<Mutex<HashMap<Generation, usize>>> = LazyLock::new(Default::default);

pub(crate) fn is_delivery(pid: u32, started: u64) -> bool {
    let entries = DELIVERIES.lock().unwrap_or_else(|e| e.into_inner());
    entries.keys().any(|&(owner, birth)| {
        owner == pid
            && match birth {
                Birth::Pending => true,
                #[cfg(any(
                    test,
                    all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")
                ))]
                Birth::Seconds(ts) => ts == started,
                Birth::Exact(born) => view::seconds(born) == started,
            }
    })
}

pub(crate) fn is_exact_delivery(pid: u32, born: u64) -> bool {
    born != 0
        && DELIVERIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&(pid, Birth::Exact(born)))
}

#[must_use]
pub(crate) struct DeliveryGuard(Option<Generation>);

#[cfg(any(
    test,
    all(feature = "agy-r6-harness", debug_assertions, target_os = "macos")
))]
pub(crate) fn register_delivery(pid: u32, started: u64) -> DeliveryGuard {
    let key = (pid, Birth::Seconds(started));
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
                if key.1 == Birth::Pending {
                    use crate::monitor::hook_listener::view;
                    if let Some(info) = view::process(key.0) {
                        remove(&mut entries, key);
                        let exact = (key.0, Birth::Exact(info.born));
                        *entries.entry(exact).or_default() += 1;
                        self.0 = Some(exact);
                    }
                }
                Ok(false)
            }
            Err(e) => Err(e),
            Ok(Some(_)) => {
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
    let (child, pid, born) = spawn()?;
    let key = (pid, born.map_or(Birth::Pending, Birth::Exact));
    *entries.entry(key).or_default() += 1;
    Ok((child, DeliveryGuard(Some(key))))
}

/// 只读当前已连接宿主的参数，不读取环境。必须用进程原始出生刻度包住参数查询。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn connected_launch(pid: u32, born: u64) -> Option<Launch> {
    launch_with_start_mode(pid, born, false)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn launch_with_start_mode(pid: u32, born: u64, multi_on_start: bool) -> Option<Launch> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let p = view::process(pid)?;
    if p.born != born {
        return None;
    }
    let mut sys = System::new();
    let id = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[id]),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let proc = sys.process(id)?;
    let args = proc
        .cmd()
        .get(1..)?
        .iter()
        .map(|s| s.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    let args = crate::r6_harness::host_args(&p, &args);
    (view::process(pid).as_ref() == Some(&p)).then(|| classify_inner(&args, true, multi_on_start))
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn agy_r6_t13_02_lost_owner() {
    let (mut child, mut registration) = spawn_delivery(|| {
        let child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        Ok::<_, ()>((child, pid, Some(123)))
    })
    .unwrap();
    let pid = child.id();
    // 将等待交给另一所有者，模拟不再持有 waitpid 的登记方。
    let mut status = 0;
    assert_eq!(
        unsafe { libc::waitpid(pid as i32, &mut status, 0) },
        pid as i32
    );
    assert_eq!(
        registration
            .poll_child(&mut child)
            .err()
            .and_then(|e| e.raw_os_error()),
        Some(libc::ECHILD)
    );
    assert!(is_exact_delivery(pid, 123));
}
