//! Windows 新建会话的**可信归属原语**：直接以真实 TUI 可执行体起一个独占控制台进程，
//! 持实际 `Child` 句柄与创建代际（`GetProcessTimes` FILETIME），生产定位只认本请求
//! 直接启动的根进程。**不按目录里同名进程猜、不按窗口里有输入框猜。**
//!
//! # 为什么需要（取代旧的「同目录 + 进程名 + 新鲜度」锚定）
//!
//! 旧 `inject::create::find_tui_pid` 的判据是「同名进程 + cwd 相同 + 启动时刻新鲜」。
//! 同目录里的**既有** TUI、同名 MCP 子进程、甚至同镜像的 server 进程都可能满足，
//! 唯一性依赖「同目录同工具只有一个实例」这个并不可靠的前提。共享新建要求
//! **「这次请求起的 TUI 恰一个」**，判据必须是可证的因果关系，而不是统计相似性：
//!
//! - 根 = 本进程经 `CreateProcess` 直接拉起的 `opencode.exe`（`CREATE_NEW_CONSOLE`），
//!   pid 来自 `Child::id()`，创建时刻来自**同一句柄**的 `GetProcessTimes`；
//! - 生产目标 = 镜像一致且原始 FILETIME 全等的根自身；后代不自动确认；
//! - 无法确认根身份 → `Ambiguous` 或 `Pending`（拒绝发送，绝不猜）；
//!   根不在/代际变了 → `RootGone`（PID 复用不认）。
//!
//! # 起窗形态（为什么不用 conhost/cwd `cmd /k`）
//!
//! 直接 `CreateProcess(<真实 opencode.exe>, <调用方固定 argv …>, CREATE_NEW_CONSOLE)`：
//! - 根进程**本身就是** TUI，不需要再经 `cmd /k` 引入一层无法核验的宿主身份；
//! - **参数决策表不在本模块**：固定 argv（如 OpenCode 的 `--standalone`）由调用方
//!   （共享创建入口，T1 冻结的工具参数）组装后原样传入，本原语只负责受控直起与归属；
//! - 不用 `wt.exe`：Windows Terminal 是常驻宿主，进程树交给它之后无法证明
//!   「哪个标签属于本次请求」，按设计**不放行**（宁可失败，也不冒发错窗口的险）；
//! - 首句**绝不**作为命令行参数（命令行对所有本机进程可见，且会绕过输入法/编辑语义）。
//!
//! # 单位与精度
//!
//! 所有创建时刻统一为 **Unix 毫秒**（FILETIME 100ns ÷ 10_000 再减纪元偏移）。
//! sysinfo 的 `start_time()` 是整秒——仅用于后代的**粗序**判据（带
//! [`CHILD_CREATION_SLACK_MS`] 松量吸收截断误差）；根进程与锚代的等值比较只用
//! 直接 `GetProcessTimes` 的真值（生产 `snapshot_processes` 对根节点强制回填真值）。
//!
//! 纯核 [`pick_target`] 零系统调用、跨平台可测；Windows 生产装配（spawn/snapshot/
//! locate）在本文件底部 cfg 门控。

use std::path::Path;

/// 根创建代际（`GetProcessTimes` 的 CreationTime，Unix 毫秒）。PID 会被复用，
/// **必须**与创建时刻成对使用；只比 PID 等于把 PID 复用当成同一进程。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchAnchor {
    pub root_pid: u32,
    pub root_created: u64,
    pub root_creation_filetime: Option<u64>,
}

/// 定位到的 TUI 目标：pid + 创建代际（发包前复核用；只剩 pid 的"锚定"不成立）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TuiTarget {
    pub pid: u32,
    pub created: u64,
    pub creation_filetime: Option<u64>,
}

/// 定位结论。`Found` 之外一律视为「**不可发包**」：调用方按失败/继续轮询处置，
/// 不得把 `Pending`/`Ambiguous` 当作「大概就是这个 pid」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocateOutcome {
    /// 唯一可信目标（根自身或唯一可证后代）
    Found(TuiTarget),
    /// 根在且代际一致，但尚无镜像命中的候选（TUI 还没起来/还在 exec 链上）
    Pending,
    /// 存在多个同镜像、同根后代且无法收窄到唯一——拒绝猜
    Ambiguous,
    /// 根进程已不在，或其创建代际与锚不符（PID 复用 / 被替换）
    RootGone,
}

/// 定位作用域：期望的真实可执行体（T1 `ResolvedProgram` 的绝对入口/真实 binary）
/// 与目标目录（只用于**歧义收窄**，不作为「同目录即目标」的判据）。
#[derive(Debug, Clone, Copy)]
pub struct LaunchScope<'a> {
    pub expected_program: &'a Path,
    pub cwd: &'a str,
}

/// 进程快照节点（纯数据，测试直接构造；生产由 [`snapshot_processes`] 采集）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcNode {
    pub pid: u32,
    pub parent: Option<u32>,
    /// 完整镜像路径（`QueryFullProcessImageNameW` / sysinfo `exe()`）；读不到则空串
    pub image: String,
    /// 创建时刻（Unix 毫秒）
    pub created: u64,
    /// 进程工作目录（sysinfo `cwd()`；读不到则 `None`）
    pub cwd: Option<String>,
}

/// 创建时刻松量（毫秒）：sysinfo 的整秒精度对后代只做粗序判据，「子不早于父」在
/// 截断误差内允许 1s。根进程与锚代的等值比较**不**使用本松量（逐值相等）。
pub const CHILD_CREATION_SLACK_MS: u64 = 1_000;

/// 父链回溯深度上限（防御异常快照/环；正常 TUI 链深 < 10）。
pub const ROOT_CHAIN_MAX_DEPTH: usize = 64;

/// 路径比较归一：统一分隔符、去 `\\?\` 前缀、去尾部 `\`、ASCII 小写。
///
/// 大小写折叠在生产面（Windows）是真实语义；跨平台纯核测试用同一规则保持
/// 确定性（本原语的生产消费面只在 Windows）。
pub fn normalize_image_path(raw: &str) -> String {
    let mut text = raw.trim().replace('/', "\\");
    for prefix in [r"\\?\", r"\\.\"] {
        if let Some(stripped) = text.strip_prefix(prefix) {
            text = stripped.to_string();
            break;
        }
    }
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text.to_ascii_lowercase()
}

fn image_matches(actual: &str, expected: &Path) -> bool {
    if actual.is_empty() {
        return false;
    }
    normalize_image_path(actual) == normalize_image_path(&expected.to_string_lossy())
}

fn cwd_matches(actual: Option<&str>, expected: &str) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    if actual.trim().is_empty() || expected.trim().is_empty() {
        return false;
    }
    normalize_image_path(actual) == normalize_image_path(expected)
}

/// 节点是否是根的**经父链可证**后代（每级「子创建时刻不早于父 - 松量」，最终到达根）。
fn is_proven_descendant(
    node: &ProcNode,
    root: &ProcNode,
    index: &std::collections::HashMap<u32, &ProcNode>,
) -> bool {
    let mut current = node;
    for _ in 0..ROOT_CHAIN_MAX_DEPTH {
        let Some(parent_pid) = current.parent else {
            return false;
        };
        if parent_pid == root.pid {
            return current.created + CHILD_CREATION_SLACK_MS >= root.created;
        }
        let Some(parent) = index.get(&parent_pid) else {
            return false;
        };
        if current.created + CHILD_CREATION_SLACK_MS < parent.created {
            return false; // 子早于父 = 快照矛盾/PID 复用残迹，链不可证
        }
        current = parent;
    }
    false
}

/// 纯核定位：根在场且代际一致 → 先认根自身（起窗时我们就是拿 `expected_program`
/// 直接拉起的，镜像一致即「根就是 TUI」，这是构造事实不是相似性推断）；根镜像不符
/// （被包装/转发形态）才看**经父链可证**的后代：唯一即 `Found`，零 `Pending`，
/// 多则仅用 cwd 等值收窄（仍须唯一，否则 `Ambiguous`——绝不猜）。
pub fn pick_target(
    nodes: &[ProcNode],
    anchor: &LaunchAnchor,
    scope: &LaunchScope<'_>,
) -> LocateOutcome {
    let index: std::collections::HashMap<u32, &ProcNode> =
        nodes.iter().map(|node| (node.pid, node)).collect();
    let Some(root) = index.get(&anchor.root_pid).copied() else {
        return LocateOutcome::RootGone;
    };
    // 代际等值：PID 复用（同名另一个进程）在这里被拒，不进入候选面。
    if root.created != anchor.root_created {
        return LocateOutcome::RootGone;
    }
    if image_matches(&root.image, scope.expected_program) {
        return LocateOutcome::Found(TuiTarget {
            pid: root.pid,
            created: root.created,
            creation_filetime: None,
        });
    }
    let mut candidates: Vec<&ProcNode> = nodes
        .iter()
        .filter(|node| node.pid != root.pid && is_proven_descendant(node, root, &index))
        .filter(|node| image_matches(&node.image, scope.expected_program))
        .collect();
    match candidates.len() {
        0 => LocateOutcome::Pending,
        1 => LocateOutcome::Found(TuiTarget {
            pid: candidates[0].pid,
            created: candidates[0].created,
            creation_filetime: None,
        }),
        _ => {
            // 歧义收窄：只按「cwd 等值」过滤一次；过滤后必须仍唯一，否则 Ambiguous。
            candidates.retain(|node| cwd_matches(node.cwd.as_deref(), scope.cwd));
            match candidates.len() {
                1 => LocateOutcome::Found(TuiTarget {
                    pid: candidates[0].pid,
                    created: candidates[0].created,
                    creation_filetime: None,
                }),
                _ => LocateOutcome::Ambiguous,
            }
        }
    }
}

// ==== Windows 生产装配 ====

/// 起窗后持有的根进程（`Child` 必须存活到交付判定结束：句柄失效会让「代际可读」
/// 这条证据链断开；drop 不杀进程，窗口/TUI 由用户与工具自己管理）。
#[cfg(windows)]
#[derive(Debug)]
pub struct TrackedLaunch {
    pub anchor: LaunchAnchor,
    /// 根进程句柄的持有者：仅用于「本请求的根仍存活」这一生命周期约束。drop 不杀
    /// 进程；窗口/TUI 由用户与工具自己管理。生产消费者（共享创建管线）经
    /// [`Self::root_alive`]/[`locate_tui`] 复核，不直接读本字段——故保留但允许未读。
    #[allow(dead_code)]
    child: std::process::Child,
}

#[cfg(windows)]
impl TrackedLaunch {
    /// 根进程仍在本代际（进程在 + 创建时刻与锚全等）。离开本函数后任何发包前
    /// 复核都必须经 `locate_tui`/本方法，不得回用缓存结论。
    pub fn root_alive(&self) -> bool {
        self.anchor.root_creation_filetime.is_some()
            && crate::services::opencode_native::process_creation(self.anchor.root_pid)
                == self.anchor.root_creation_filetime
    }

    /// 根 pid（与锚同源）
    pub fn root_pid(&self) -> u32 {
        self.anchor.root_pid
    }
}

#[cfg(windows)]
fn filetime_ms(value: windows::Win32::Foundation::FILETIME) -> Option<u64> {
    let raw = (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime);
    // FILETIME 纪元 = 1601-01-01；Unix 纪元偏移 = 11644473600000 ms
    (raw / 10_000).checked_sub(11_644_473_600_000)
}

#[cfg(windows)]
fn child_creation_filetime(child: &std::process::Child) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::System::Threading::GetProcessTimes;
    let (mut creation, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    let handle = HANDLE(child.as_raw_handle());
    unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }.ok()?;
    if exit.dwHighDateTime != 0 || exit.dwLowDateTime != 0 {
        return None;
    }
    Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

/// 直接读取某 pid 的创建时刻（Unix 毫秒）。进程已退出/不可查询 → `None`
/// （`None` 是「读不到」，调用方必须按不可证处理，绝不装饰成「仍在」）。
#[cfg(windows)]
pub fn process_creation_ms(pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let (mut creation, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: OpenProcess 成功返回本进程拥有的句柄；GetProcessTimes 写四个 FILETIME。
    let result = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        result
    };
    result.ok()?;
    // exit 时刻非零 = 进程已退出（即便句柄仍可查询）
    if exit.dwHighDateTime != 0 || exit.dwLowDateTime != 0 {
        return None;
    }
    filetime_ms(creation)
}

/// 读取某 pid 的完整镜像路径（`QueryFullProcessImageNameW`；失败 `None`）。
#[cfg(windows)]
pub fn process_image(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    // SAFETY: 缓冲与长度成对传入；成功后 len 被写为实际字符数（不含 NUL）。
    let result = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        result
    };
    result.ok()?;
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

/// 直接拉起真实 TUI 可执行体（**固定参数由调用方给**——本原语不复制任何工具的
/// 参数决策表，也不持有任务状态）：独占新控制台、注入 `DISABLE_AUTOUPDATER=1`、
/// 剥离 Claude 会话管道变量。**首句绝不作为命令行参数。**
///
/// 起窗后立即读根代际；读不到根代际 = 本请求无法证明归属 → 终止刚拉起的进程并
/// 结构化失败（宁可不留无法归属的窗口）。
#[cfg(windows)]
pub fn spawn_tui_console(
    program: &Path,
    args: &[String],
    cwd: &str,
) -> Result<TrackedLaunch, String> {
    spawn_tui_console_with_password(program, args, cwd, None)
}

/// 直接起窗并仅向子进程环境传递服务密码。
#[cfg(windows)]
pub fn spawn_tui_console_with_password(
    program: &Path,
    args: &[String],
    cwd: &str,
    password: Option<&str>,
) -> Result<TrackedLaunch, String> {
    use std::os::windows::process::CommandExt;
    /// CREATE_NEW_CONSOLE：新控制台窗（TUI 的宿主），与既有 conhost 回退同值。
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    if let Some(password) = password {
        cmd.env("OPENCODE_PASSWORD", password);
    }
    cmd.env("DISABLE_AUTOUPDATER", "1");
    // 与 create 既有环境红线同源：新建会话不得继承启动者的 Claude 会话管道变量
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if crate::inject::resume::CREATE_ENV_RM_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
        {
            cmd.env_remove(key.as_ref());
        }
    }
    // 绝对路径起窗不走 cmd 的「当前目录优先」面；该变量作纵深防御（子进程解析一致）
    cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    if !cwd.is_empty() {
        cmd.current_dir(cwd);
    }
    cmd.creation_flags(CREATE_NEW_CONSOLE);
    let child = super::detached::spawn_detached(&mut cmd, super::detached::ConsoleMode::OwnConsole)
        .map_err(|_| "LAUNCH_SPAWN_FAIL: 终端启动失败".to_string())?;
    let root_pid = child.id();
    let Some(root_creation_filetime) = child_creation_filetime(&child) else {
        let mut child = child;
        let _ = child.kill();
        return Err(format!(
            "LAUNCH_ROOT_UNVERIFIED: 已拉起 pid {root_pid} 但读不到创建代际，无法证明窗口归属，已终止该进程"
        ));
    };
    Ok(TrackedLaunch {
        anchor: LaunchAnchor {
            root_pid,
            root_created: (root_creation_filetime / 10_000).saturating_sub(11_644_473_600_000),
            root_creation_filetime: Some(root_creation_filetime),
        },
        child,
    })
}

/// 进程全量快照（sysinfo 枚举 + 完整镜像路径 + cwd）。根节点创建时刻由直接查询
/// **回填真值**（sysinfo 只有整秒，不能用于代际等值）。
#[cfg(windows)]
pub fn snapshot_processes(anchor: &LaunchAnchor) -> Vec<ProcNode> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::Always)
            .with_cwd(UpdateKind::Always),
    );
    let mut nodes: Vec<ProcNode> = system
        .processes()
        .iter()
        .map(|(pid, process)| {
            let pid = pid.as_u32();
            let created = if pid == anchor.root_pid {
                // 根节点优先用真值；读不到时保留 sysinfo 粗值，代际比较会在纯核
                // 判据处如实落 RootGone（等值不成立），不会误认。
                process_creation_ms(pid).unwrap_or_else(|| process.start_time() * 1_000)
            } else {
                process.start_time() * 1_000
            };
            ProcNode {
                pid,
                parent: process.parent().map(|parent| parent.as_u32()),
                image: process
                    .exe()
                    .map(|path| path.to_string_lossy().to_string())
                    .unwrap_or_default(),
                created,
                cwd: process.cwd().map(|path| path.to_string_lossy().to_string()),
            }
        })
        .collect();
    // sysinfo 漏枚举根节点时补一条（镜像经直接查询取）；补不到就让纯核落 RootGone。
    if !nodes.iter().any(|node| node.pid == anchor.root_pid) {
        if let (Some(image), Some(created)) = (
            process_image(anchor.root_pid),
            process_creation_ms(anchor.root_pid),
        ) {
            nodes.push(ProcNode {
                pid: anchor.root_pid,
                parent: None,
                image,
                created,
                cwd: None,
            });
        }
    }
    nodes
}

/// `Found` 之后的精确代际收紧（纯核，测试主入口）：`exact = None`（OS 读不到）→
/// `Pending`（不可证 = 不发）；精确值早于根 → `Ambiguous`（父链不可证，fail-closed）；
/// 否则以**精确值**为准返回唯一目标（调用方此后只认 `TuiTarget.created` 精确值）。
pub fn tighten_found(
    candidate_pid: u32,
    exact_created: Option<u64>,
    anchor: &LaunchAnchor,
) -> LocateOutcome {
    match exact_created {
        None => LocateOutcome::Pending,
        Some(exact) if exact < anchor.root_created => LocateOutcome::Ambiguous,
        Some(exact) => LocateOutcome::Found(TuiTarget {
            pid: candidate_pid,
            created: exact,
            creation_filetime: None,
        }),
    }
}

/// 生产定位：只接受镜像匹配的直接根进程，并核对原始 FILETIME。
/// 后代的父链只有整秒时间证据，不足以排除 PID 复用，因此不自动确认。
/// 每次调用重新取快照，不复用上一轮结论。
#[cfg(windows)]
pub fn locate_tui(anchor: &LaunchAnchor, scope: &LaunchScope<'_>) -> LocateOutcome {
    let Some(root_filetime) = anchor.root_creation_filetime else {
        return LocateOutcome::RootGone;
    };
    if crate::services::opencode_native::process_creation(anchor.root_pid) != Some(root_filetime) {
        return LocateOutcome::RootGone;
    }
    let nodes = snapshot_processes(anchor);
    match pick_target(&nodes, anchor, scope) {
        LocateOutcome::Found(candidate) => {
            // 后代的父链目前只有整秒时间证据，不能证明 PID 未被复用。
            if candidate.pid != anchor.root_pid {
                return LocateOutcome::Ambiguous;
            }
            let Some(filetime) = crate::services::opencode_native::process_creation(candidate.pid)
            else {
                return LocateOutcome::Pending;
            };
            if filetime != root_filetime {
                return LocateOutcome::RootGone;
            }
            let created = (filetime / 10_000).saturating_sub(11_644_473_600_000);
            if crate::services::opencode_native::process_creation(anchor.root_pid)
                != Some(root_filetime)
            {
                return LocateOutcome::RootGone;
            }
            LocateOutcome::Found(TuiTarget {
                pid: candidate.pid,
                created,
                creation_filetime: Some(filetime),
            })
        }
        other => other,
    }
}

/// 发包前的归属复核（**每次动作前调用**）：根代际仍全等 + 重新定位得到的唯一目标
/// 与已锚定目标 (pid, 精确 created) 完全一致。任一不成立即不可发包。
#[cfg(windows)]
pub fn confirm_target(anchor: &LaunchAnchor, target: &TuiTarget, scope: &LaunchScope<'_>) -> bool {
    if anchor.root_creation_filetime.is_none()
        || target.creation_filetime.is_none()
        || crate::services::opencode_native::process_creation(anchor.root_pid)
            != anchor.root_creation_filetime
    {
        return false;
    }
    match locate_tui(anchor, scope) {
        LocateOutcome::Found(current) => {
            current.pid == target.pid
                && current.created == target.created
                && current.creation_filetime == target.creation_filetime
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn node(
        pid: u32,
        parent: Option<u32>,
        image: &str,
        created: u64,
        cwd: Option<&str>,
    ) -> ProcNode {
        ProcNode {
            pid,
            parent,
            image: image.to_string(),
            created,
            cwd: cwd.map(str::to_string),
        }
    }

    fn anchor(pid: u32, created: u64) -> LaunchAnchor {
        LaunchAnchor {
            root_pid: pid,
            root_created: created,
            root_creation_filetime: None,
        }
    }

    fn scope<'a>(program: &'a Path, cwd: &'a str) -> LaunchScope<'a> {
        LaunchScope {
            expected_program: program,
            cwd,
        }
    }

    fn exe() -> PathBuf {
        PathBuf::from(r"C:\tools\opencode\opencode.exe")
    }

    #[test]
    fn root_itself_is_target_when_image_matches() {
        let program = exe();
        let nodes = vec![node(
            100,
            Some(9),
            r"C:\tools\opencode\opencode.exe",
            5_000,
            Some(r"C:\projects\alpha"),
        )];
        assert_eq!(
            pick_target(
                &nodes,
                &anchor(100, 5_000),
                &scope(&program, r"C:\projects\alpha")
            ),
            LocateOutcome::Found(TuiTarget {
                pid: 100,
                created: 5_000,
                creation_filetime: None,
            })
        );
    }

    #[test]
    fn unique_proven_descendant_is_found() {
        let program = exe();
        let nodes = vec![
            node(100, Some(9), r"C:\Windows\System32\cmd.exe", 5_000, None),
            node(
                200,
                Some(100),
                r"C:\tools\opencode\opencode.exe",
                5_400,
                None,
            ),
        ];
        assert_eq!(
            pick_target(
                &nodes,
                &anchor(100, 5_000),
                &scope(&program, r"C:\projects\alpha")
            ),
            LocateOutcome::Found(TuiTarget {
                pid: 200,
                created: 5_400,
                creation_filetime: None,
            })
        );
    }

    #[test]
    fn grandchild_chain_is_followed() {
        let program = exe();
        // 根不是目标镜像（包装/转发形态）；孙经父链可证 → 唯一命中
        let nodes = vec![
            node(100, Some(9), r"C:\Windows\System32\cmd.exe", 5_000, None),
            node(200, Some(100), r"C:\tools\opencode\helper.exe", 5_200, None),
            node(
                300,
                Some(200),
                r"C:\tools\opencode\opencode.exe",
                5_600,
                Some(r"C:\projects\alpha"),
            ),
        ];
        assert_eq!(
            pick_target(
                &nodes,
                &anchor(100, 5_000),
                &scope(&program, r"C:\projects\alpha")
            ),
            LocateOutcome::Found(TuiTarget {
                pid: 300,
                created: 5_600,
                creation_filetime: None,
            })
        );
    }

    /// 根镜像一致时根就是目标（构造事实：起窗就是用该镜像直起的），不因同链上另有
    /// 同镜像派生进程而歧义——派生进程不是本请求的独立 TUI。
    #[test]
    fn root_image_match_wins_over_descendants() {
        let program = exe();
        let nodes = vec![
            node(
                100,
                Some(9),
                r"C:\tools\opencode\opencode.exe",
                5_000,
                Some(r"C:\elsewhere"),
            ),
            node(
                300,
                Some(100),
                r"C:\tools\opencode\opencode.exe",
                5_600,
                Some(r"C:\projects\alpha"),
            ),
        ];
        assert_eq!(
            pick_target(
                &nodes,
                &anchor(100, 5_000),
                &scope(&program, r"C:\projects\alpha")
            ),
            LocateOutcome::Found(TuiTarget {
                pid: 100,
                created: 5_000,
                creation_filetime: None,
            })
        );
    }

    #[test]
    fn no_candidate_is_pending() {
        let program = exe();
        let nodes = vec![node(
            100,
            Some(9),
            r"C:\Windows\System32\cmd.exe",
            5_000,
            None,
        )];
        assert_eq!(
            pick_target(&nodes, &anchor(100, 5_000), &scope(&program, r"C:\p")),
            LocateOutcome::Pending
        );
    }

    #[test]
    fn two_matching_descendants_without_distinguisher_is_ambiguous() {
        let program = exe();
        let nodes = vec![
            node(100, Some(9), r"C:\Windows\System32\cmd.exe", 5_000, None),
            node(
                200,
                Some(100),
                r"C:\tools\opencode\opencode.exe",
                5_400,
                Some(r"C:\p"),
            ),
            node(
                300,
                Some(100),
                r"C:\tools\opencode\opencode.exe",
                5_600,
                Some(r"C:\p"),
            ),
        ];
        assert_eq!(
            pick_target(&nodes, &anchor(100, 5_000), &scope(&program, r"C:\p")),
            LocateOutcome::Ambiguous
        );
    }

    #[test]
    fn ambiguous_candidates_narrowed_by_cwd() {
        let program = exe();
        let nodes = vec![
            node(100, Some(9), r"C:\Windows\System32\cmd.exe", 5_000, None),
            node(
                200,
                Some(100),
                r"C:\tools\opencode\opencode.exe",
                5_400,
                Some(r"C:\other"),
            ),
            node(
                300,
                Some(100),
                r"C:\tools\opencode\opencode.exe",
                5_600,
                Some(r"C:\projects\alpha"),
            ),
        ];
        assert_eq!(
            pick_target(
                &nodes,
                &anchor(100, 5_000),
                &scope(&program, r"C:\projects\alpha")
            ),
            LocateOutcome::Found(TuiTarget {
                pid: 300,
                created: 5_600,
                creation_filetime: None,
            })
        );
    }

    #[test]
    fn same_image_outside_root_chain_is_ignored() {
        let program = exe();
        // 322 是同镜像但父链不指向根 100 —— 既有旧窗口，绝不作为候选
        let nodes = vec![
            node(100, Some(9), r"C:\Windows\System32\cmd.exe", 5_000, None),
            node(
                322,
                Some(9),
                r"C:\tools\opencode\opencode.exe",
                5_100,
                Some(r"C:\p"),
            ),
        ];
        assert_eq!(
            pick_target(&nodes, &anchor(100, 5_000), &scope(&program, r"C:\p")),
            LocateOutcome::Pending
        );
    }

    #[test]
    fn root_missing_is_root_gone() {
        let program = exe();
        let nodes = vec![node(
            200,
            Some(100),
            r"C:\tools\opencode\opencode.exe",
            5_400,
            None,
        )];
        assert_eq!(
            pick_target(&nodes, &anchor(100, 5_000), &scope(&program, r"C:\p")),
            LocateOutcome::RootGone
        );
    }

    #[test]
    fn root_generation_change_is_root_gone() {
        let program = exe();
        let nodes = vec![node(
            100,
            Some(9),
            r"C:\tools\opencode\opencode.exe",
            9_999,
            None,
        )];
        assert_eq!(
            pick_target(&nodes, &anchor(100, 5_000), &scope(&program, r"C:\p")),
            LocateOutcome::RootGone
        );
    }

    #[test]
    fn child_created_before_parent_breaks_chain() {
        let program = exe();
        let nodes = vec![
            node(100, Some(9), r"C:\Windows\System32\cmd.exe", 10_000, None),
            node(
                200,
                Some(100),
                r"C:\tools\opencode\opencode.exe",
                1_000,
                None,
            ),
        ];
        assert_eq!(
            pick_target(&nodes, &anchor(100, 10_000), &scope(&program, r"C:\p")),
            LocateOutcome::Pending
        );
    }

    #[test]
    fn truncated_second_precision_within_slack_is_accepted() {
        let program = exe();
        // 后代 sysinfo 整秒截断可能比根真值早 <1s：松量内仍认。
        let nodes = vec![
            node(100, Some(9), r"C:\Windows\System32\cmd.exe", 10_900, None),
            node(
                200,
                Some(100),
                r"C:\tools\opencode\opencode.exe",
                10_000,
                None,
            ),
        ];
        assert_eq!(
            pick_target(&nodes, &anchor(100, 10_900), &scope(&program, r"C:\p")),
            LocateOutcome::Found(TuiTarget {
                pid: 200,
                created: 10_000,
                creation_filetime: None,
            })
        );
    }

    #[test]
    fn image_path_comparison_normalizes_case_and_prefixes() {
        assert_eq!(
            normalize_image_path(r"\\?\C:\Tools\OpenCode\opencode.exe"),
            normalize_image_path("c:/tools/opencode/opencode.exe")
        );
        assert_eq!(
            normalize_image_path(r"C:\Tools\OpenCode\"),
            r"c:\tools\opencode"
        );
    }

    /// 非根候选只有整秒精度时不得直接作为发包依据：OS 精确代际读不到 = 不可证。
    #[test]
    fn tighten_without_exact_generation_is_pending() {
        assert_eq!(
            tighten_found(200, None, &anchor(100, 5_000)),
            LocateOutcome::Pending
        );
    }

    /// 精确代际早于根 = 父链结论与 OS 事实矛盾，fail-closed。
    #[test]
    fn tighten_with_generation_before_root_is_ambiguous() {
        assert_eq!(
            tighten_found(200, Some(4_000), &anchor(100, 5_000)),
            LocateOutcome::Ambiguous
        );
    }

    /// 收紧后目标携精确代际（此后复核只认这个值）。
    #[test]
    fn tighten_with_exact_generation_returns_precise_target() {
        assert_eq!(
            tighten_found(200, Some(5_432), &anchor(100, 5_000)),
            LocateOutcome::Found(TuiTarget {
                pid: 200,
                created: 5_432,
                creation_filetime: None,
            })
        );
    }
}
