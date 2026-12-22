//! 新建会话状态机内核（spec §4）：C4 进程锚定段——起窗后按「目标目录 cwd + 新进程 +
//! start_time 新鲜度」发现 TUI 进程并记 pid（spec §4 第 3 步），后续屏读/按键/注入
//! 全部锚定该 pid，不受同项目多实例干扰（陈旧实例按 start_time 下界滤除）；C5 弹窗
//! 处置状态机段——信任框/更新框红线键序处置 + idle 门首句注入（spec §4 第 4 步），
//! 纯内核零 IO（屏读/按键/注入经 [`CreateDeps`] 缝，无真实 sleep），物化等待归 C6。

use crate::inject::anchor_ledger::{detect, scenario, slot};

/// TUI 进程名集合（m9r_e2e launch_cli 同口径：四家统一——原生 exe / node / bun；
/// kimi 无特判，`{tool}.exe` 即其原生进程名 kimi.exe）
fn tui_names(tool: &str) -> Vec<String> {
    vec![
        format!("{tool}.exe"),
        "node.exe".to_string(),
        "bun.exe".to_string(),
    ]
}

/// 候选判据（纯函数）：进程 cwd 与目标目录归一化后相等，且进程名命中该工具的 TUI
/// 进程名集合（大小写不敏感——Windows 进程名大小写随启动方式漂移；中间壳
/// cmd.exe / powershell.exe 天然不命中）。
fn is_tui_candidate(tool: &str, proc_cwd: &str, proc_name: &str, want_cwd: &str) -> bool {
    proc_cwd == want_cwd
        && tui_names(tool)
            .iter()
            .any(|n| n.eq_ignore_ascii_case(proc_name))
}

/// 陈旧过滤后取最新候选（C4 评审 Important 1 的纯核）：`start_time + 1 >=
/// not_before`（+1s 松量吸收 sysinfo 秒级分辨率——恰在入口前 1s 内启动的进程仍算
/// 新起）中 start_time 最大者；start_time 并列取更小 pid（HashMap 迭代序不定，
/// 结论必须确定）。无合格候选 → None（调用方继续轮询至超时）。
fn freshest_candidate(candidates: &[(u32, u64)], not_before: u64) -> Option<u32> {
    candidates
        .iter()
        .filter(|(_, st)| *st + 1 >= not_before)
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
        .map(|(pid, _)| *pid)
}

/// 候选树取根（2026-10-02 冒烟实机定案）：TUI 会派生同名/同名族子进程——
/// **MCP server 子进程**（node.exe，cwd 继承自 TUI = 目标目录）在「名字 + cwd +
/// 新鲜度」判据下与 TUI 本体不可区分（冒烟实证：锚到 claude 的 context7-mcp
/// node → 该进程控制台空 → 屏读 30s 全空行）。取根 = **父进程不是候选**的候选
/// （TUI 本体的父是 cmd 壳；MCP 子的父是 TUI ∈ 候选 → 被排除）。全被排除（理
/// 论不可达，父子闭环）时回退全候选。返回 (pid, start_time) 根集（调用方接
/// [`freshest_candidate`]）。
fn candidate_roots(candidates: &[(u32, u64, Option<u32>)]) -> Vec<(u32, u64)> {
    let pids: std::collections::HashSet<u32> = candidates.iter().map(|(pid, _, _)| *pid).collect();
    let roots: Vec<(u32, u64)> = candidates
        .iter()
        .filter(|(_, _, parent)| !parent.is_some_and(|p| pids.contains(&p)))
        .map(|(pid, st, _)| (*pid, *st))
        .collect();
    if roots.is_empty() {
        candidates.iter().map(|(pid, st, _)| (*pid, *st)).collect()
    } else {
        roots
    }
}

/// TUI 锚定的**终判 = 控制台有画面**（2026-10-02 冒烟实机三轮定案）：「名字 +
/// cwd + 新鲜度 + 取根」仍不可区分 TUI 本体与派生进程——冒烟实证两类干扰物：
/// ① npm bin 的 claude.exe 首进程是**短命蹦床**（拉起真 TUI 后 2-3s 内自退，冒烟
/// 两次实证：锚定 pid 在首个屏读前已死 → 屏读全 None → 15 轮未识别）；② TUI 的
/// **MCP server 子进程**（`cmd /c npx` 链的 node.exe，cwd 继承自 TUI = 目标目录，
/// 父链根也是 cmd 壳）以 `CREATE_NO_WINDOW` 拥有**私有空控制台**——附加成功但
/// CONOUT$ 全空行。终判：候选的屏幕读**非空行**才算 TUI（TUI 首帧即有画面；
/// 私有空控制台/已死进程恒空）→ 其余继续轮询。
fn screen_has_content(pid: u32) -> bool {
    #[cfg(windows)]
    {
        match crate::inject::windows_console::read_screen_window(pid) {
            Ok(lines) => lines.iter().any(|l| !l.trim().is_empty()),
            Err(_) => false, // 附加失败（已死/无控制台）= 非锚定对象
        }
    }
    // 屏读是 Windows 能力（windows_console 模块 cfg 门控）；非 Windows 无终判手段
    // → 恒 false = find_tui_pid 必然超时。create 管线本就只装配 Windows（Mac 后补
    // 批将带 AppleScript 屏读），此分支只为非 Windows 构建（Linux CI）编译不破。
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

/// 锚定存活复核轮数（评审 P1-3 蹦床竞态，2026-10-03）：npm 短命蹦床（claude.exe
/// 首进程，拉起真 TUI 后 2–3s 自退）与真 TUI **共享控制台**——屏读非空分不出两
/// 者；轮询落在「TUI 已绘屏、蹦床未退」窗口会锚到必死 pid → 后续屏读全 None、
/// 15 轮未识别白等失败。定案：选中后不立即返回，连续 [`ANCHOR_CONFIRM_ROUNDS`]
/// 轮（1.2s 步距）复核「进程仍在 + 屏读仍非空」才定锚。2 轮 = 2.4s：首锚最早
/// 发生在 TUI 绘屏（启动 ≈1s 后），1 + 2.4 > 蹦床寿命上限 3s，竞态窗全覆盖。
const ANCHOR_CONFIRM_ROUNDS: u32 = 2;

/// 复核单步决策（纯函数可测）：`pending` = (候选 pid, 剩余轮数)。进程已死或屏
/// 读转空 → 弃锚；存活 → 轮数递减；归零 → 定锚返回。
#[derive(Debug, PartialEq, Eq)]
enum ConfirmStep {
    /// 定锚：返回该 pid
    Return(u32),
    /// 继续复核（剩余轮数）
    Keep(u32, u32),
    /// 弃锚（候选已死/屏空——蹦床自退的典型形态，落回重新发现）
    Drop,
}

fn anchor_confirm_step(pending: (u32, u32), alive: bool, screen_ok: bool) -> ConfirmStep {
    if !alive || !screen_ok {
        return ConfirmStep::Drop;
    }
    let left = pending.1.saturating_sub(1);
    if left == 0 {
        ConfirmStep::Return(pending.0)
    } else {
        ConfirmStep::Keep(pending.0, left)
    }
}

/// 起窗后轮询发现 TUI pid（sysinfo cwd + 进程名 + start_time 新鲜度 + 候选取根 +
/// **屏读内容终判** + **选中后存活复核**（P1-3 蹦床竞态，见 [`ANCHOR_CONFIRM_ROUNDS`]，
/// 定锚前共多耗 ≈2.4s）；超时 Err 中文回执）。刷新口径与 resume 效果回查同源
/// （with_cmd + with_cwd Always）：sysinfo 0.39 的 `ProcessRefreshKind::nothing()`
/// 起底再选择性开 cmd/cwd（`refresh_processes` 默认 Kind 不刷 cwd/cmd，必须
/// specifics 显式刷——见 resume.rs `refresh_cmd_snapshot` 的实测登记；cwd 部分
/// 与 adapter 主扫描同款。0.32→0.39 迁移：`new()`→`nothing()`，与 main e431352 同规）。
///
/// 陈旧实例防误锚（C4 评审 Important 1）：入口记 `not_before`（UNIX epoch 秒），
/// 仅认 `start_time + 1 >= not_before` 的候选（见 [`freshest_candidate`]）——同目录
/// 陈旧同工具实例、起窗前已在跑的同名 node/bun 脚本一律滤除；无合格候选继续
/// 轮询至超时。
///
/// **调用方契约（C5 评审 I2，C6 必须遵守）**：必须在 resume_spawner 返回后**立即**
/// 调用——新鲜度下界以本函数入口为基准，起窗与轮询之间不得插入 >1s 的耗时步骤，
/// 否则新 TUI 自身会被误滤为陈旧实例（假超时）；若装配时序确实收不进 1s，调宽
/// [`freshest_candidate`] 的松量（单点可调，测试同步改）。
///
/// **C-8**：本函数（不带 launch 标记）只用于旧调用面/实机 E2E 探针，**不提供**
/// 「该 pid 由本次启动产生」的证明。首键前归属必须走
/// [`find_tui_pid_attributed`]。
pub fn find_tui_pid(
    tool: &str,
    dir: &std::path::Path,
    timeout: std::time::Duration,
) -> Result<u32, String> {
    find_tui_pid_inner(tool, dir, timeout, None)
}

/// 归属未证明时的失败码前缀（api.rs 据此映射 task 失败码 `attribution_unproven`）。
pub const ATTRIBUTION_UNPROVEN_CODE: &str = "CREATE_ATTRIBUTION_UNPROVEN";

/// 生产唯一可用的归属证明来源标识（与 `CreatePidAnchor.launch_attribution` 同词）。
pub const LAUNCH_ATTRIBUTION_MARKER_ENV: &str = "launch_marker_env";

/// **C-8 首键前归属**：只锚定「目标进程环境里带本次 launch 唯一标记」的 TUI。
///
/// 为什么目录 / 最新 PID / 同名 / 相同首句都不够：同工具同目录并发启动时，另一
/// 个由用户（或其他实例）启动的进程同样满足这些条件；「只剩一个新 PID」也可能是
/// 外部启动。唯一可复核的关联是**本次 spawn 写入的环境标记**随继承链进入目标
/// 进程（S2 实测 conhost/WT 4/4 透传同通道），且外部进程无法预知该 nonce。
///
/// 语义：
/// - 命中标记 → 返回 pid（首枚处置键/首句之前调用方即可据此确信归属）；
/// - 进程环境读不到（权限 / 平台不支持 / 空环境）→ **不算证明**，继续轮询；
/// - 超时仍无已证候选 → Err([`ATTRIBUTION_UNPROVEN_CODE`])，调用方必须保留已起
///   窗事实、原请求与「待核对」，**不得**退回「最新 PID」猜测注入。
///
/// 已知边界（如实申报）：Windows Terminal 单实例接管（已有 WindowsTerminal
/// 进程时 `wt` 把请求转交既有实例）的 env 继承链未实机验证——若标记未继承，
/// 本函数只会超时（未证明），不会误注入；macOS 构建当前不装配本管线。
pub fn find_tui_pid_attributed(
    tool: &str,
    dir: &std::path::Path,
    timeout: std::time::Duration,
    launch_marker: &str,
) -> Result<u32, String> {
    find_tui_pid_inner(tool, dir, timeout, Some(launch_marker))
}

/// 进程环境里是否携带本次 launch 标记（纯函数，可测）：
/// - `Ok(true)` = 找到同名键且值等于 `marker`（本次启动的唯一证明）；
/// - `Ok(false)` = 环境可读但无该键或值不同；
/// - `Err` = 环境为空/读不到（权限、平台不支持）——**不是**证明，调用方必须继续
///   轮询直到超时，不得降级成「最新 PID」。
fn environ_has_launch_marker(environ: &[std::ffi::OsString], marker: &str) -> Result<bool, String> {
    if environ.is_empty() {
        return Err("process_environ_unreadable".to_string());
    }
    for entry in environ {
        let entry = entry.to_string_lossy();
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        let name_matches = if cfg!(windows) {
            key.eq_ignore_ascii_case(crate::inject::resume::CREATE_LAUNCH_MARKER_ENV)
        } else {
            key == crate::inject::resume::CREATE_LAUNCH_MARKER_ENV
        };
        if name_matches {
            return Ok(value == marker);
        }
    }
    Ok(false)
}

fn process_launch_marker_match(process: &sysinfo::Process, marker: &str) -> Result<bool, String> {
    environ_has_launch_marker(process.environ(), marker)
}

/// **C-8 候选过滤纯核**：`roots` = 目录/名字命中的候选根 `(pid, start_time)`，
/// `marks` = 与之一一对应的归属复核结果。只保留「start_time 新鲜（+1s 松量）且
/// 归属复核为 Ok(true)」的候选。
///
/// 关键性质（必验反例 4）：同工具同目录的**外部窗口**即使更晚就绪（start_time
/// 更新）、同名、首句相同，只要它的环境里没有本次 launch 标记（`Ok(false)`）
/// 或环境读不到（`Err`），就会被排除——`freshest_candidate` 之后已无它，后续
/// 零处置键、零正文。
fn attributed_live_roots(
    roots: &[(u32, u64)],
    marks: &[Result<bool, String>],
    not_before: u64,
) -> Vec<(u32, u64)> {
    roots
        .iter()
        .zip(marks.iter())
        .filter(|((_, st), mark)| *st + 1 >= not_before && matches!(mark, Ok(true)))
        .map(|((pid, st), _)| (*pid, *st))
        .collect()
}

fn find_tui_pid_inner(
    tool: &str,
    dir: &std::path::Path,
    timeout: std::time::Duration,
    launch_marker: Option<&str>,
) -> Result<u32, String> {
    let want = crate::monitor::cwd::normalize_cwd_for_match(&dir.to_string_lossy());
    // 时钟早于纪元（异常态）→ 0：fail-open 不过滤，仅失去防误锚保护
    let not_before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let t0 = std::time::Instant::now();
    let mut cwd_self_checked = false;
    // 归属复核失败计数（仅诊断用：超时回执要能区分「没找到 TUI」与「找到了但
    // 环境标记读不到/不匹配」）
    let mut marker_unreadable = 0usize;
    let mut marker_mismatch = 0usize;
    // 存活复核中的候选（P1-3）：Some((pid, 剩余轮数))——选中不即返，见
    // [`ANCHOR_CONFIRM_ROUNDS`] doc；复核期间不再跑发现（已锚定语义）
    let mut pending: Option<(u32, u32)> = None;
    loop {
        let mut system = sysinfo::System::new();
        let mut refresh = sysinfo::ProcessRefreshKind::nothing()
            .with_cmd(sysinfo::UpdateKind::Always)
            .with_cwd(sysinfo::UpdateKind::Always);
        if launch_marker.is_some() {
            // 归属复核要求读取目标进程环境；仅带标记的调用面承担该开销。
            refresh = refresh.with_environ(sysinfo::UpdateKind::Always);
        }
        system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, true, refresh);
        // 首轮一次性自检（C4 评审 Minor 3，resume.rs 先例）：自身进程 cwd 读不到 =
        // 刷新配置在本机失效，cwd 判据将恒假阴性——log::error 点名诊断，不改控制流
        if !cwd_self_checked {
            cwd_self_checked = true;
            let self_cwd_empty = sysinfo::get_current_pid()
                .ok()
                .and_then(|pid| system.process(pid))
                .and_then(|self_proc| self_proc.cwd())
                .map(|c| c.to_string_lossy().trim().is_empty())
                .unwrap_or(true);
            if self_cwd_empty {
                log::error!(
                    "进程 cwd 刷新为空（sysinfo 未读到自身进程 cwd），find_tui_pid 的 \
                     cwd 判据将恒假阴性——超时回执将不反映真实原因，请检查刷新配置"
                );
            }
        }
        // 存活复核（P1-3）：上轮选中的候选先过「进程仍在 + 屏读仍非空」——蹦床
        // 自退在此暴露（进程表已无该 pid → Drop → 本轮落回重新发现，真 TUI 会以
        // 根候选身份重新入选）；复核通过（Return）才定锚返回。
        // **C-8**：带 launch 标记时，复核轮也必须**再次**确认环境标记仍在——蹦床
        // 与真 TUI 共享控制台，环境是分清「本次启动的进程树」的判据。
        let mut confirm_kept = false;
        if let Some(p) = pending.take() {
            let process = system.process(sysinfo::Pid::from_u32(p.0));
            let alive = process.is_some();
            let marker_ok = match (process, launch_marker) {
                (Some(process), Some(marker)) => {
                    matches!(process_launch_marker_match(process, marker), Ok(true))
                }
                _ => launch_marker.is_none(),
            };
            match anchor_confirm_step(p, alive, alive && marker_ok && screen_has_content(p.0)) {
                ConfirmStep::Return(pid) => return Ok(pid),
                ConfirmStep::Keep(pid, left) => {
                    pending = Some((pid, left));
                    confirm_kept = true;
                }
                ConfirmStep::Drop => {}
            }
        }
        if !confirm_kept {
            // 收集全部判据命中者（含父 pid）→ 候选树取根（MCP 直子排除）→ 新鲜度
            // 过滤 → **launch 标记归属**（C-8）→ 屏读内容终判
            let mut candidates: Vec<(u32, u64, Option<u32>)> = Vec::new();
            for (pid, process) in system.processes() {
                if let Some(cwd) = process.cwd() {
                    if is_tui_candidate(
                        tool,
                        &crate::monitor::cwd::normalize_cwd_for_match(&cwd.to_string_lossy()),
                        &process.name().to_string_lossy(),
                        &want,
                    ) {
                        candidates.push((
                            pid.as_u32(),
                            process.start_time(),
                            process.parent().map(|p| p.as_u32()),
                        ));
                    }
                }
            }
            let roots = candidate_roots(&candidates);
            // C-8：只保留「新鲜 + 携带本次 launch 标记（且环境可读）+ 屏非空」的根。
            // 任一候选未通过标记复核即被排除——同目录的外部窗口即使更晚就绪、PID
            // 更新、首句相同，也进不了 `live`，后续不会对它发任何键/正文。
            let mut marks = Vec::with_capacity(roots.len());
            for (pid, _start_time) in &roots {
                let mark = match system.process(sysinfo::Pid::from_u32(*pid)).map(|process| {
                    match launch_marker {
                        Some(marker) => process_launch_marker_match(process, marker),
                        // 无标记调用面（实机探针/兼容）：不做归属复核，恒通过。
                        None => Ok(true),
                    }
                }) {
                    Some(mark) => mark,
                    None => Err("process_vanished".to_string()),
                };
                marks.push(mark);
            }
            let live = attributed_live_roots(&roots, &marks, not_before);
            for mark in &marks {
                match mark {
                    Ok(true) => {}
                    Ok(false) => marker_mismatch += 1,
                    Err(_) => marker_unreadable += 1,
                }
            }
            let live: Vec<(u32, u64)> = live
                .into_iter()
                .filter(|(pid, _)| screen_has_content(*pid))
                .collect();
            // 多个非空屏（同目录多实例 = 配对不确定域）取最新——freshest 复用并列
            // 裁决；选中入复核（P1-3：不即返，先存活复核 ANCHOR_CONFIRM_ROUNDS 轮）
            if let Some(pid) = freshest_candidate(&live, not_before) {
                pending = Some((pid, ANCHOR_CONFIRM_ROUNDS));
            }
        }
        if t0.elapsed() >= timeout {
            if launch_marker.is_some() {
                // 码前缀写字面量：`check-error-codes.mjs` 只认字面量形态，
                // 用 `{ATTRIBUTION_UNPROVEN_CODE}` 插值会被当成"未迁移裸串"计入棘轮。
                // 常量本身保留——`api.rs:11885` 依赖 `starts_with(ATTRIBUTION_UNPROVEN_CODE)`。
                // 两者必须同值（下方有测试守护）。
                return Err(format!(
                    "CREATE_ATTRIBUTION_UNPROVEN: 起窗后 {timeout:?} 内未发现可证明属于本次启动的 \
                     {tool} 进程（目录 {}；环境标记不可读轮 {marker_unreadable} 次、不匹配轮 \
                     {marker_mismatch} 次）——未注入任何按键或首句，请人工核对终端现场",
                    dir.display()
                ));
            }
            return Err(format!(
                "CREATE_WINDOW_TIMEOUT: 起窗后 {timeout:?} 内未发现 {tool} 进程（目录 {}）；\
                 若终端窗口确已弹出且进程在跑，疑似被 start_time 新鲜度过滤\
                 （见函数 doc 调用方契约）",
                dir.display()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(1200));
    }
}

// ===== C5 弹窗处置状态机（spec §4 第 4 步；探测定案 §4-§7）=====

/// 新建会话状态机的状态列（C5 内核只产出 [`CreateStatus::WaitingMaterialize`] 与
/// [`CreateStatus::Failed`] 两态；`OpeningTerminal` / `DialogHandling` /
/// `InjectingFirst` / `Done` 由 C6 的起窗前置段与物化等待段产出——枚举一次列全，
/// C6 直接复用，不再扩列）。
#[derive(Debug, PartialEq, Eq)]
pub enum CreateStatus {
    /// 终端已起、TUI 尚未锚定（C6 起窗前置段）
    OpeningTerminal,
    /// 弹窗处置中（C6 任务 phase 归类用；内核失败前不单独暴露中间态）
    DialogHandling,
    /// 首句注入动作进行中（C6 消费）
    InjectingFirst,
    /// 首句已注入，等待会话物化落盘（C5 内核成功终态；物化等待归 C6）
    WaitingMaterialize,
    /// 会话已物化，携带回读到的 session_id（C6 物化等待产出）
    Done {
        /// 物化后的会话 id
        session_id: String,
    },
    /// 失败：`phase` = 失败所处阶段（dialog_handling / injecting_first），`code` =
    /// 失败码（机器可判），`message` = 中文回执（人可读）
    Failed {
        /// 失败所处阶段
        phase: &'static str,
        /// 失败码（network_wall / login_wall / onboard_wall / unrecognized_screen /
        /// key_failed / inject_failed）
        code: String,
        /// 中文回执
        message: String,
    },
}

/// 新建会话入参（起窗前置在 C6；本内核只消费 `tool` 与 `composed`）
pub struct Params {
    /// 工具 id（claude / codex / kimi / opencode，与 adapter 的 tool_id 同域）
    pub tool: String,
    /// 目标目录（C6 起窗前置段消费；本内核不读——pub 字段无 dead_code 告警，
    /// 同 C2 PathReject 先例）
    pub dir: std::path::PathBuf,
    /// 未加移动端标签的原始首句（C6 物化段消费；本内核不读）
    pub first_message: String,
    /// 实际注入输入框的首句（已带移动端标签）
    pub composed: String,
    /// codex hooks 审查框的**核验式信任**决策（C8 用户在场裁决 2026-10-02）：
    /// true = 调用方已核验本机 codex hooks.json 全条目命中 兔维斯 指纹
    /// （`monitor::hooks::codex_hooks_all_ours`）→ 遇 create_hooks 框发 '2'
    /// （Trust all——信任的确是 兔维斯 自己注册的 hooks，远程创建的状态上报闭环）；
    /// false = 混杂/核验失败/非 codex 工具 → 发 esc（屏面明示 esc skip，不信任
    /// 只解锁 composer）。调用方预计算，内核保持纯函数。
    pub hooks_trust_ok: bool,
}

/// 管线结果：终态 + 全程实发键流水 + 弹窗处置留痕（`(场景, 实发键序)`；onboard
/// 失败留 `(create_onboard, [])` 空键序，未识别轮不留痕）
#[derive(Debug, PartialEq, Eq)]
pub struct CreateOutcome {
    /// 终态
    pub status: CreateStatus,
    /// 全程实发键的顺序流水（处置键 + 无他）
    pub keys_sent: Vec<String>,
    /// 弹窗处置留痕
    pub dialog_log: Vec<(String, Vec<String>)>,
}

/// 弹窗处置缝（C6 生产装配真屏读/真注入；测试用记录型假体）。pid 实参由缝闭包
/// 绑定真 pid（C4 [`find_tui_pid`] 的产物），内核一律传占位 0——pid 无关。
pub struct CreateDeps<'a> {
    /// 屏读：返回当前屏各行（原大小写）；None = 读屏失败（按未识别轮计）
    pub screen: &'a dyn Fn(u32) -> Option<Vec<String>>,
    /// 发键（键名 wire 词，如 "down" / "enter" / "2"）
    pub send_key: &'a dyn Fn(u32, &str) -> Result<(), String>,
    /// 注入文本（首句）
    pub send_text: &'a dyn Fn(u32, &str) -> Result<(), String>,
}

/// 屏读步距（spec §4.4 探测同口径 2s；**消费契约：C6 真缝闭包在每次屏读前 sleep
/// 本值**——内核零真实睡眠，步距语义由缝承载：主会话裁决，C5 报告登记；处置→idle
/// 的沉降亦由本步距近似覆盖）
pub const SCREEN_POLL_STEP_MS: u64 = 2000;
/// 处置键间隔（探测 P3a；**消费契约：C6 send_key 真缝闭包在发键前 sleep 本值**）
pub const KEY_GAP_MS: u64 = 1500;
/// 连续未识别轮上限（15 轮 × 2s = 30s 单阶段窗）
pub const MAX_MISSED_ROUNDS: usize = 15;
/// 单场景处置尝试上限（C5 评审 I1）：同屏反复在场 = 键可能未生效，无上限会导致
/// 无界发键且 C6 单飞额度被永久占用；超限按 `dialog_stuck` 失败终止
pub const MAX_DISPOSAL_ATTEMPTS_PER_SCENARIO: usize = 3;
/// idle 门双读确认轮数（C8 冒烟实机定案，run_pipeline ③ 段 doc 有根因全文）：
/// claude 启动横幅也带 idle 锚文案，单读命中会在信任框出现前误注入
pub const IDLE_CONFIRM_ROUNDS: usize = 2;
/// 物化等待预算（C6）：轮数上限 × [`SCREEN_POLL_STEP_MS`] = 15 × 2s = 30s。预算以
/// 「轮数 × 步距」表达而非墙钟 deadline——真缝下与 30s 等价，而步距睡眠由真缝闭包
/// 承载（见 [`SCREEN_POLL_STEP_MS]` 消费契约），测试缝零真实时钟依赖（C6 报告登记）。
pub const MATERIALIZE_MAX_ROUNDS: usize = 15;

/// D21 固定工具。Antigravity 只允许官方 agy 的独立交互新建入口，不能落入通用终端注入。
pub const CREATE_TOOLS: &[&str] = &["claude", "codex", "kimi", "opencode", "antigravity"];

/// PATH 安装探测（C6 工具门第三道）：Windows 用 `where <tool>`（spec §2 口径
/// 「安装探测 = PATH 解析（`where <tool>`）」——cmd 按 PATHEXT 解析，npm 全局垫片
/// 只有 `claude.cmd`/无扩展名壳而无 `.exe`，目录扫描 `<tool>.exe` 会把 claude/
/// codex/opencode 误判未安装（C6 评审 C1 本机实测：`where claude` 命中
/// `claude.cmd`）；`where` 与 `cmd /k` 的解析口径一致——探测通过 ⇔ 起窗可起）。
/// 非 Windows 保持 PATH 目录裸名扫描。进程级 OnceLock 缓存
/// （`resume::windows_terminal_path` 先例：首调一次探测，四家一并缓存）。白名单外
/// 工具防御性 false。
pub fn tool_installed(tool: &str) -> bool {
    if tool == "antigravity" {
        return crate::services::antigravity_quota::installed_path().is_ok();
    }
    static CACHE: std::sync::OnceLock<std::collections::HashMap<&'static str, bool>> =
        std::sync::OnceLock::new();
    let map = CACHE.get_or_init(|| {
        CREATE_TOOLS
            .iter()
            .filter(|&&t| t != "antigravity")
            .map(|&t| (t, probe_cli_on_path(t)))
            .collect()
    });
    map.get(tool).copied().unwrap_or(false)
}

/// 单工具探测（无缓存——缓存层在 [`tool_installed`]）。
fn probe_cli_on_path(tool: &str) -> bool {
    if cfg!(windows) {
        std::process::Command::new("where")
            .arg(tool)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|l| !l.trim().is_empty())
            })
    } else {
        std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
    }
}

/// 处置键序（2026-09-27 探测定案 §4/§5 红线；账本管「认屏」，键序是引擎域常量）：
/// - claude 信任框默认 ❯ No, exit（危险默认）——直按 Enter=退出，必须 ↓+Enter；
/// - codex 更新框默认 Update now（动全局 npm）——'2'=Skip（esc 无效、Enter 禁用）；
/// - codex/kimi 信任框默认即信任项，Enter 直通；其余（opencode 无信任框，占位不达）。
fn disposal_keys(tool: &str, sc: &str) -> Vec<&'static str> {
    match (tool, sc) {
        ("claude", s) if s == scenario::CREATE_TRUST => vec!["down", "enter"],
        ("codex", s) if s == scenario::CREATE_UPDATE => vec!["2"],
        _ => vec!["enter"],
    }
}

/// 首装不可处置态的专属失败码与中文回执（探测定案 §6；需真人，自动管线不发键）
fn onboard_failure(tool: &str) -> (&'static str, String) {
    match tool {
        "claude" => (
            "network_wall",
            "claude 首装网络墙（无法连接 Anthropic 服务），需真人处置——自动管线不发键终止"
                .to_string(),
        ),
        "codex" => (
            "login_wall",
            "codex 登录墙（需真人登录），需真人处置——自动管线不发键终止".to_string(),
        ),
        _ => (
            "onboard_wall",
            "新会话首装屏需真人初始化——自动管线不发键终止".to_string(),
        ),
    }
}

/// 当前屏是否「处置对象在场」：TITLE 与 CONFIRM **同屏在场**才算（缺一即未命中——
/// codex 残留更新横幅 TITLE-only、处置后残留标题正是此形态，不处置不盲打）。
/// 更新框先于信任框（探测定案：codex 启动即弹更新框，处置完才见信任框）。
/// 四家 CONFIRM 行齐备（claude 双选项 / codex 双形态 / kimi `❯ trust this folder`
/// 带 ❯ 标记锚定选项行——标题行是其超集子串，不带标记会使 TITLE 单独满足合取）。
fn disposal_scenario(lowered: &[String], tool: &str) -> Option<&'static str> {
    [
        scenario::CREATE_UPDATE,
        scenario::CREATE_TRUST,
        scenario::CREATE_HOOKS,
    ]
    .iter()
    .copied()
    .find(|&sc| {
        detect(lowered, tool, sc, slot::TITLE).is_some()
            && detect(lowered, tool, sc, slot::CONFIRM).is_some()
    })
}

/// OpenCode 创建弹窗在场判据（**显式拒绝**，见 run_pipeline ⓪ 段）：任一创建场景锚
/// 命中（不限 TITLE+CONFIRM 合取——半屏也是「有东西在等用户」）或屏面存在 dialog
/// 解析器认可的编号选项簇。`lowered` = 已小写化屏行（账本匹配用），`screen` = 原文
/// （编号簇解析用；解析器自带大小写无关的行模式）。
fn opencode_dialog_present(lowered: &[String], screen: &[String]) -> bool {
    for sc in [
        scenario::CREATE_TRUST,
        scenario::CREATE_UPDATE,
        scenario::CREATE_HOOKS,
        scenario::CREATE_ONBOARD,
    ] {
        if detect(lowered, "opencode", sc, slot::TITLE).is_some()
            || detect(lowered, "opencode", sc, slot::CONFIRM).is_some()
            || detect(lowered, "opencode", sc, slot::PRESENT).is_some()
        {
            return true;
        }
    }
    crate::inject::dialog::parse_dialog_options(screen).is_some()
}

/// 「未识别界面」兜底失败（红线：不盲打——keys_sent 只含此前处置已发的键，
/// 未识别屏上一键未发）
fn fail_unrecognized(
    keys_sent: Vec<String>,
    dialog_log: Vec<(String, Vec<String>)>,
) -> CreateOutcome {
    CreateOutcome {
        status: CreateStatus::Failed {
            phase: "dialog_handling",
            code: "unrecognized_screen".to_string(),
            message: format!(
                "连续 {MAX_MISSED_ROUNDS} 轮未命中信任框/更新框/idle 任一已知锚\
                 （含读屏失败轮）——按「不盲打」红线终止，未对未识别界面发送任何键"
            ),
        },
        keys_sent,
        dialog_log,
    }
}

/// 新建会话管线主循环：读屏 → 认屏（账本 [`detect`]）→ 处置/注入。纯内核零 IO——
/// 屏读/按键/注入全部经 [`CreateDeps`] 缝调用，**无真实 sleep**（步距常量
/// [`SCREEN_POLL_STEP_MS`] 等由 C6 真缝闭包消费）。
///
/// 每屏优先级（spec §4 第 4 步）：
/// 1. `create_onboard` 命中 → 立即 [`CreateStatus::Failed`]（专属失败码，**不发键**）；
/// 2. `create_update` / `create_trust` 的 TITLE 与 CONFIRM 同屏在场 → 按
///    [`disposal_keys`] 红线键序处置，本屏消费完毕后继续下一轮读屏；
/// 3. `create_idle` PRESENT 命中 → 注入首句（**只发一次**）→
///    [`CreateStatus::WaitingMaterialize`] 返回（物化等待归 C6）；
/// 4. 都未命中（含「TITLE 在场、CONFIRM 不在场」半屏形态）→ 未识别轮 +1；
///    连续 [`MAX_MISSED_ROUNDS`] 轮（含屏读返回 None）→ unrecognized 失败。
pub fn run_pipeline(deps: &CreateDeps, p: &Params) -> CreateOutcome {
    let mut keys_sent: Vec<String> = Vec::new();
    let mut dialog_log: Vec<(String, Vec<String>)> = Vec::new();
    let mut missed = 0usize;
    let mut idle_streak = 0usize;
    let mut disposal_attempts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    loop {
        // pid 实参为占位 0：缝闭包负责绑定真 pid（C4 find_tui_pid 产物），内核 pid 无关
        let Some(screen) = (deps.screen)(0) else {
            missed += 1;
            idle_streak = 0; // 读屏失败打断「连续」链（idle 双读确认，见 ③）
            if missed >= MAX_MISSED_ROUNDS {
                return fail_unrecognized(keys_sent, dialog_log);
            }
            continue;
        };
        let lowered: Vec<String> = screen.iter().map(|l| l.to_lowercase()).collect();
        // ⓪ OpenCode 显式拒绝（2026-12-08）：该工具没有任何已核验的创建弹窗账本条目，
        // 而 `disposal_keys` 的兜底键序是 `enter`——一旦屏面出现未知的编号选项簇或
        // 任意创建场景锚，默认路径会盲按干预用户终端。判据不依赖「当前账本里恰好
        // 没有 opencode 条目」：① 任一 create_trust/update/hooks/onboard 场景命中
        // （含 TITLE-only 半屏形态）；② 或屏面存在 ≥2 项连续编号簇（dialog 解析器
        // 的在场判据）。命中即失败，**零键零文本**。
        if p.tool == "opencode" && opencode_dialog_present(&lowered, &screen) {
            dialog_log.push(("opencode_dialog_present".to_string(), Vec::new()));
            return CreateOutcome {
                status: CreateStatus::Failed {
                    phase: "dialog_handling",
                    code: "dialog_present".to_string(),
                    message: "OpenCode 新窗出现未核验的确认/选项对话框——不代按任何键，\
                              请到终端人工处理（本次未发送首句）"
                        .to_string(),
                },
                keys_sent,
                dialog_log,
            };
        }
        // ① 首装不可处置态：识别即失败，不发键（dialog_log 留空键序）
        if detect(&lowered, &p.tool, scenario::CREATE_ONBOARD, slot::TITLE).is_some() {
            let (code, message) = onboard_failure(&p.tool);
            dialog_log.push((scenario::CREATE_ONBOARD.to_string(), Vec::new()));
            return CreateOutcome {
                status: CreateStatus::Failed {
                    phase: "dialog_handling",
                    code: code.to_string(),
                    message,
                },
                keys_sent,
                dialog_log,
            };
        }
        // ② 弹窗处置：TITLE 与 CONFIRM 同屏在场才动手（半屏形态 = 未命中不盲打）。
        // 单场景处置尝试上限（C5 评审 I1）：键不生效时同屏会反复出现——无上限则
        // 循环永不终止且 C6 单飞额度被永久占用，超限按 dialog_stuck 终止。
        if let Some(sc) = disposal_scenario(&lowered, &p.tool) {
            let count = disposal_attempts.entry(sc.to_string()).or_insert(0);
            *count += 1;
            if *count > MAX_DISPOSAL_ATTEMPTS_PER_SCENARIO {
                dialog_log.push((sc.to_string(), Vec::new()));
                return CreateOutcome {
                    status: CreateStatus::Failed {
                        phase: "dialog_handling",
                        code: "dialog_stuck".to_string(),
                        message: format!(
                            "同一弹窗（{sc}）处置 {MAX_DISPOSAL_ATTEMPTS_PER_SCENARIO} 次仍持续\
                             在场——按键可能未生效（失焦/被吞/屏未刷新），按红线终止（未清场）"
                        ),
                    },
                    keys_sent,
                    dialog_log,
                };
            }
            // hooks 审查框核验式信任（Params.hooks_trust_ok doc 有裁决全文）：
            // 核验通过 → '2'（选中 Trust all）+ enter（确认——C8 实机定案：该框
            // 数字键只移动高亮不确认，框上明示「enter confirm」）→ 兔维斯 功能闭环；
            // 混杂/失败 → esc（屏面明示 esc skip——不信任只解锁，保守不代用户做
            // 混杂态信任决定）
            let keys: Vec<String> = if sc == scenario::CREATE_HOOKS {
                if p.hooks_trust_ok {
                    vec!["2".to_string(), "enter".to_string()]
                } else {
                    vec!["esc".to_string()]
                }
            } else {
                disposal_keys(&p.tool, sc)
                    .into_iter()
                    .map(String::from)
                    .collect()
            };
            let mut round_sent: Vec<String> = Vec::new();
            for k in &keys {
                if let Err(e) = (deps.send_key)(0, k) {
                    // 留痕对称（C5 评审 M1）：失败轮也记已发前缀——
                    // 「dialog_log 键序拼接 ⊆ keys_sent」回查不变量保持
                    dialog_log.push((sc.to_string(), round_sent.clone()));
                    return CreateOutcome {
                        status: CreateStatus::Failed {
                            phase: "dialog_handling",
                            code: "key_failed".to_string(),
                            message: format!("处置键 {k} 发送失败：{e}"),
                        },
                        keys_sent,
                        dialog_log,
                    };
                }
                keys_sent.push(k.clone());
                round_sent.push(k.clone());
            }
            dialog_log.push((sc.to_string(), keys));
            missed = 0;
            idle_streak = 0; // 处置轮打断 idle 连击（弹窗在场的屏不算 idle）
            continue; // 本屏消费完毕，继续下一轮读屏
        }
        // ③ idle 门（**双读确认**，C8 冒烟实机定案）：claude 启动横幅也带 idle 锚
        // 文案（"? for shortcuts" 提示行）——横幅是瞬态（信任框紧随其后），单读
        // 命中即注入会把首句打进横幅、撞上随后出现的信任框（首句被吞 + 红线键序
        // 无法实机复核）。idle 锚**连续两轮**在场才注入：瞬态横幅撑不过两轮，稳态
        // composer 恒在场；处置/未识别/读屏失败轮清零连击。
        if detect(&lowered, &p.tool, scenario::CREATE_IDLE, slot::PRESENT).is_some() {
            idle_streak += 1;
            if idle_streak < IDLE_CONFIRM_ROUNDS {
                continue; // 首读只记连击——下一轮仍 idle 才注入
            }
            if let Err(e) = (deps.send_text)(0, &p.composed) {
                return CreateOutcome {
                    status: CreateStatus::Failed {
                        phase: "injecting_first",
                        code: "inject_failed".to_string(),
                        message: format!("首句注入失败：{e}"),
                    },
                    keys_sent,
                    dialog_log,
                };
            }
            return CreateOutcome {
                status: CreateStatus::WaitingMaterialize,
                keys_sent,
                dialog_log,
            };
        }
        // ④ 未识别轮（含屏读 TITLE-only 半屏形态）
        missed += 1;
        idle_streak = 0; // 未识别轮打断 idle 连击
        if missed >= MAX_MISSED_ROUNDS {
            return fail_unrecognized(keys_sent, dialog_log);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::cwd::normalize_cwd_for_match as norm;
    #[test]
    fn tui_candidate_matches_cwd_and_name_case_insensitive() {
        // cwd 大小写折叠语义在平台层（cwd::normalize 仅 Windows 小写化）——Linux
        // 用同形双写法（分隔符差异仍归一），Windows 用大小写变体（两平台都真）
        let (cwd_a, cwd_b) = if cfg!(windows) {
            (r"E:\proj\demo", "e:/proj/demo")
        } else {
            ("/proj/demo", "/proj/demo/")
        };
        assert!(is_tui_candidate(
            "claude",
            &norm(cwd_a),
            "claude.exe",
            &norm(cwd_b)
        ));
        assert!(is_tui_candidate(
            "codex",
            &norm(r"E:\p"),
            "node.exe",
            &norm(r"E:\p")
        ));
        assert!(!is_tui_candidate(
            "claude",
            &norm(r"E:\other"),
            "claude.exe",
            &norm(r"E:\p")
        ));
        assert!(!is_tui_candidate(
            "kimi",
            &norm(r"E:\p"),
            "cmd.exe",
            &norm(r"E:\p")
        ));
        assert!(!is_tui_candidate(
            "kimi",
            &norm(r"E:\p"),
            "powershell.exe",
            &norm(r"E:\p")
        ));
        // 大小写不敏感的真锁（C4 评审 Minor 2）：Windows 进程名大小写随启动方式漂移
        assert!(is_tui_candidate(
            "claude",
            &norm(r"E:\p"),
            "CLAUDE.EXE",
            &norm(r"E:\p")
        ));
    }

    /// 陈旧实例滤除（C4 评审 Important 1 的纯核）：start_time 远早于 not_before 的
    /// 候选一律不合格 → None（调用方继续轮询至超时，不误锚旧实例）
    #[test]
    fn freshest_candidate_filters_stale_instances() {
        assert_eq!(freshest_candidate(&[(111, 100), (222, 105)], 1_000), None);
    }

    /// 最新者胜出 + +1s 松量（sysinfo 秒级分辨率）+ 并列取更小 pid（HashMap 迭代序
    /// 不定，结论必须确定）
    #[test]
    fn freshest_candidate_picks_latest_with_slack_and_stable_tiebreak() {
        // not_before=1_004：1_000 陈旧（+1=1_001<1_004）被滤；1_005 合格 → 222
        assert_eq!(
            freshest_candidate(&[(111, 1_000), (222, 1_005)], 1_004),
            Some(222)
        );
        // 恰在入口前 1s 内启动（start_time = not_before - 1）仍算新起
        assert_eq!(freshest_candidate(&[(333, 1_003)], 1_004), Some(333));
        // start_time 并列 → 更小 pid
        assert_eq!(
            freshest_candidate(&[(999, 1_005), (100, 1_005)], 1_004),
            Some(100)
        );
    }

    /// 空集 → None
    #[test]
    fn freshest_candidate_empty_yields_none() {
        assert_eq!(freshest_candidate(&[], 1_000), None);
    }

    /// 候选树取根（冒烟实机定案）：TUI 本体（父 = cmd 壳，非候选）胜出；
    /// MCP server 子进程（父 = TUI ∈ 候选）被排除——「名字 + cwd」判据对
    /// 两者不可区分，父链是唯一判别面。
    #[test]
    fn candidate_roots_excludes_tui_children() {
        // claude.exe(100, 父 cmd=9) + node.exe(200, 父 claude=100)：取根 → 100
        assert_eq!(
            candidate_roots(&[(100, 1_005, Some(9)), (200, 1_006, Some(100))]),
            vec![(100, 1_005)]
        );
        // codex node 树：node TUI(300, 父 cmd=9) + node 子(310, 父 300) → 根 300
        assert_eq!(
            candidate_roots(&[(300, 1_005, Some(9)), (310, 1_006, Some(300))]),
            vec![(300, 1_005)]
        );
        // 父 pid 未知（None）= 根；父子闭环全排除 → 回退全候选（防御臂）
        assert_eq!(candidate_roots(&[(400, 1_005, None)]), vec![(400, 1_005)]);
        assert_eq!(
            candidate_roots(&[(500, 1_005, Some(500))]),
            vec![(500, 1_005)]
        );
    }

    /// 存活复核（P1-3 蹦床竞态）：进程已死 / 屏读转空 → 弃锚（蹦床自退的两形态）
    #[test]
    fn anchor_confirm_step_drops_dead_or_empty_screen() {
        assert_eq!(
            anchor_confirm_step((9, 2), false, true),
            ConfirmStep::Drop,
            "进程已死（蹦床自退）→ 弃锚"
        );
        assert_eq!(
            anchor_confirm_step((9, 2), true, false),
            ConfirmStep::Drop,
            "屏读转空 → 弃锚"
        );
    }

    /// 存活复核递减链：2 轮起 Keep(1) → 再轮 Return——存活 + 屏非空才走到定锚
    #[test]
    fn anchor_confirm_step_decrements_then_returns() {
        assert_eq!(
            anchor_confirm_step((9, 2), true, true),
            ConfirmStep::Keep(9, 1)
        );
        assert_eq!(
            anchor_confirm_step((9, 1), true, true),
            ConfirmStep::Return(9)
        );
    }

    /// **C-8**：launch 标记 env 复核——只有「同名键 + 同值」才算归属证明；
    /// 无该键/值不同是「可读但不匹配」，空环境是「读不到」——后两者都不是证明。
    #[test]
    fn launch_marker_env_requires_matching_key_and_value() {
        use std::ffi::OsString;
        let key = crate::inject::resume::CREATE_LAUNCH_MARKER_ENV;
        let env = |key: &str, value: &str| {
            vec![
                OsString::from("PATH=/usr/bin"),
                OsString::from(format!("{key}={value}")),
            ]
        };
        assert_eq!(
            environ_has_launch_marker(&env(key, "nonce-a"), "nonce-a"),
            Ok(true),
            "同名键同值 = 本次启动的证明"
        );
        assert_eq!(
            environ_has_launch_marker(&env(key, "nonce-b"), "nonce-a"),
            Ok(false),
            "同名键不同值 = 外部进程，不得认领"
        );
        assert_eq!(
            environ_has_launch_marker(&[OsString::from("PATH=/usr/bin")], "nonce-a"),
            Ok(false),
            "环境可读但无标记 = 不匹配"
        );
        assert_eq!(
            environ_has_launch_marker(&[], "nonce-a"),
            Err("process_environ_unreadable".to_string()),
            "empty environ means unreadable, not a successful mismatch"
        );
        // 大小写：Windows 环境变量名大小写不敏感（`GetEnvironmentStrings` 保留写入
        // 时的 casing，外部注入可能改写大小写）；Unix 严格。
        //
        // 注意：`CREATE_LAUNCH_MARKER_ENV` 本身已是全大写，`to_ascii_uppercase()`
        // 不产生任何变化，会退化成"同名同值"用例、测不到大小写语义。这里改用
        // `to_ascii_lowercase()` 构造真正不同 casing 的键。
        let other_case = env(&key.to_ascii_lowercase(), "nonce-a");
        assert_eq!(
            environ_has_launch_marker(&other_case, "nonce-a"),
            Ok(cfg!(windows)),
            "Windows 键名大小写不敏感、Unix 严格"
        );
    }

    /// **C-8**：超时错误的码前缀必须与 `ATTRIBUTION_UNPROVEN_CODE` 同值。
    ///
    /// 错误串里写字面量（`check-error-codes.mjs` 只认字面量形态，插值会被计入
    /// "未迁移裸串"棘轮），而 `api.rs:11885` 用 `starts_with(常量)` 分流失败码——
    /// 两处一旦漂移，归属未证明会被误判成 `tui_not_found`。此测试锁定同值。
    #[test]
    fn attribution_unproven_literal_prefix_matches_const() {
        assert_eq!(
            ATTRIBUTION_UNPROVEN_CODE, "CREATE_ATTRIBUTION_UNPROVEN",
            "常量值不得漂移（错误串里的字面量前缀与之同值）"
        );
    }

    /// **C-8 必验反例 4**：同工具同目录的外部窗口更晚就绪（start_time 更大）、
    /// 同名同首句——只要环境里没有本次 launch 标记，就必须被过滤掉；本次启动
    /// 的进程（标记命中）才是唯一候选。
    #[test]
    fn attributed_live_roots_excludes_later_external_window_without_marker() {
        let not_before = 1_000u64;
        // (本次启动 pid=100, st=1005) / (外部窗口 pid=200, st=1_010 更晚)
        let roots = vec![(100u32, 1_005u64), (200u32, 1_010u64)];
        let marks = vec![Ok(true), Ok(false)];
        assert_eq!(
            attributed_live_roots(&roots, &marks, not_before),
            vec![(100, 1_005)],
            "外部窗口更新更晚也不得入选"
        );
        // 只有外部窗口（无标记）→ 空集 → 上层超时按 attribution_unproven 收口。
        assert!(attributed_live_roots(&[(200, 1_010)], &[Ok(false)], not_before).is_empty());
        // 环境读不到 = 未证明，同样排除（不得降级为「最新 PID」）。
        assert!(attributed_live_roots(
            &[(300, 1_020)],
            &[Err("process_environ_unreadable".to_string())],
            not_before
        )
        .is_empty());
        // 陈旧（start_time 早于 not_before）即使标记命中也不算本次启动。
        assert!(attributed_live_roots(&[(400, 100)], &[Ok(true)], not_before).is_empty());
        // 无标记调用面（marks 恒 Ok(true)）保持旧选新行为。
        assert_eq!(
            attributed_live_roots(&roots, &[Ok(true), Ok(true)], not_before),
            vec![(100, 1_005), (200, 1_010)]
        );
    }
}

/// 管线主循环语义测试（断言逐字权威——键序红线 ×2、「不盲打」×2、onboard 专属码
/// ×2、idle 门、残留横幅不处置）。屏读假体按调用序弹屏，耗尽后恒 None（额外轮按
/// 「读屏失败 = 未识别」计）。
#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 键/文假体的 fn 项桥：闭包带 `&str` 参数无法 HRTB 泛化成
    /// `dyn Fn(u32, &str)`（Box::new+leak 链上推断不出 for<'a>），fn 项天然满足。
    fn ok_key(_pid: u32, _k: &str) -> Result<(), String> {
        Ok(())
    }
    fn ok_text(_pid: u32, _t: &str) -> Result<(), String> {
        Ok(())
    }

    /// 屏读按调用序弹 screens（耗尽后恒 None）；键/文注入均成功假体——键序从
    /// outcome.keys_sent 断言。三缝 Box::leak 成 'static（测试进程一次性分配）。
    fn deps(screens: Vec<Vec<String>>) -> CreateDeps<'static> {
        let it: &'static RefCell<std::vec::IntoIter<Vec<String>>> =
            Box::leak(Box::new(RefCell::new(screens.into_iter())));
        let screen: &'static dyn Fn(u32) -> Option<Vec<String>> =
            Box::leak(Box::new(move |_pid| it.borrow_mut().next()));
        let send_key: &'static dyn Fn(u32, &str) -> Result<(), String> =
            Box::leak(Box::new(ok_key));
        let send_text: &'static dyn Fn(u32, &str) -> Result<(), String> =
            Box::leak(Box::new(ok_text));
        CreateDeps {
            screen,
            send_key,
            send_text,
        }
    }

    fn params(tool: &str) -> Params {
        Params {
            tool: tool.into(),
            dir: "C:\\t".into(),
            first_message: "hi".into(),
            composed: "hi [mobile test-dev]".into(),
            hooks_trust_ok: false,
        }
    }

    /// claude 信任框键序红线：默认项 ❯ No, exit（危险默认）——必须 ↓+Enter，
    /// 直按 Enter=退出 claude。
    #[test]
    fn claude_trust_requires_down_then_enter() {
        let d = deps(vec![
            vec![
                "Quick safety check: Is this a project you created or one you trust?".into(),
                "❯ No, exit".into(),
            ],
            vec!["Quick safety check".into()],
            vec!["manual mode on · ? for shortcuts".into()],
            // idle 双读确认（C8 冒烟定案）：第二读仍 idle 才注入
            vec!["manual mode on · ? for shortcuts".into()],
        ]);
        let out = run_pipeline(&d, &params("claude"));
        assert!(matches!(out.status, CreateStatus::WaitingMaterialize));
        assert_eq!(out.keys_sent, vec!["down", "enter"]);
        assert_eq!(
            out.dialog_log,
            vec![(
                scenario::CREATE_TRUST.to_string(),
                vec!["down".to_string(), "enter".to_string()]
            )]
        );
    }

    /// codex 更新框先于信任框：'2'=Skip（esc 无效、Enter 禁用）→ 信任框 Enter 直通。
    #[test]
    fn codex_update_then_trust_with_char2() {
        let d = deps(vec![
            vec![
                "Update available".into(),
                "1. Update now (runs npm install -g @openai/codex)".into(),
                "2. Skip".into(),
            ],
            vec!["Update available".into()],
            vec![
                "Folder access".into(),
                "Trust this folder?".into(),
                "1. Trust and continue".into(),
            ],
            vec!["Ask Codex to do anything".into()],
            // idle 双读确认（C8 冒烟定案）：第二读仍 idle 才注入
            vec!["Ask Codex to do anything".into()],
        ]);
        let out = run_pipeline(&d, &params("codex"));
        assert!(matches!(out.status, CreateStatus::WaitingMaterialize));
        assert_eq!(out.keys_sent, vec!["2", "enter"]);
        assert_eq!(
            out.dialog_log,
            vec![
                (scenario::CREATE_UPDATE.to_string(), vec!["2".to_string()]),
                (
                    scenario::CREATE_TRUST.to_string(),
                    vec!["enter".to_string()]
                )
            ]
        );
    }

    /// 未识别界面兜底：连续 15 轮未命中 → unrecognized_screen 失败，一键未发（不盲打）。
    #[test]
    fn unrecognized_screen_fails_without_any_key() {
        let d = deps(
            (0..16)
                .map(|_| vec!["某种未识别界面".to_string()])
                .collect(),
        );
        let out = run_pipeline(&d, &params("claude"));
        assert!(
            matches!(out.status, CreateStatus::Failed { code, .. } if code == "unrecognized_screen")
        );
        assert!(out.keys_sent.is_empty());
    }

    /// 首装不可处置态：识别即专属失败码、不发键（探测定案 §6）。
    #[test]
    fn onboard_screen_fails_with_specific_code() {
        let d = deps(
            (0..2)
                .map(|_| vec!["Unable to connect to Anthropic services".into()])
                .collect(),
        );
        let out = run_pipeline(&d, &params("claude"));
        assert!(matches!(out.status, CreateStatus::Failed { code, .. } if code == "network_wall"));

        let d2 = deps(
            (0..2)
                .map(|_| vec!["Sign in with ChatGPT".into()])
                .collect(),
        );
        let o2 = run_pipeline(&d2, &params("codex"));
        assert!(matches!(o2.status, CreateStatus::Failed { code, .. } if code == "login_wall"));
    }

    /// idle 门：卡在信任框（kimi 信任框标题在场但账本无 CONFIRM 行 → 不处置，防盲打
    /// Enter 猜测）→ 15 轮未识别 → failed，首句从未发出。
    #[test]
    fn first_message_blocked_until_idle_anchor() {
        static TEXT_SENT: AtomicBool = AtomicBool::new(false);
        // 复位观察位（C5 评审 M3）：static 为测试二进制级共享，先清零消除未来
        // 复用时的并行污染面
        TEXT_SENT.store(false, Ordering::SeqCst);
        /// send_text 假体（fn 项桥 + 函数内 static 观察位：同 HRTB 缘由）
        fn text_probe(_pid: u32, _t: &str) -> Result<(), String> {
            TEXT_SENT.store(true, Ordering::SeqCst);
            Ok(())
        }
        let it: &'static RefCell<std::vec::IntoIter<Vec<String>>> =
            Box::leak(Box::new(RefCell::new(
                (0..16)
                    .map(|_| vec!["Trust this folder?".to_string()])
                    .collect::<Vec<_>>()
                    .into_iter(),
            )));
        let screen: &'static dyn Fn(u32) -> Option<Vec<String>> =
            Box::leak(Box::new(move |_pid| it.borrow_mut().next()));
        let send_key: &'static dyn Fn(u32, &str) -> Result<(), String> =
            Box::leak(Box::new(ok_key));
        let send_text: &'static dyn Fn(u32, &str) -> Result<(), String> =
            Box::leak(Box::new(text_probe));
        let d = CreateDeps {
            screen,
            send_key,
            send_text,
        };
        let out = run_pipeline(&d, &params("kimi"));
        assert!(matches!(out.status, CreateStatus::Failed { .. }));
        assert!(
            !TEXT_SENT.load(Ordering::SeqCst),
            "idle 锚未现，首句不得发出"
        );
    }

    /// codex 残留更新横幅（TITLE-only，CONFIRM 已不在场）不构成处置对象、不挡 idle
    /// ——直接注入成功、零键（探测定案 §5：残留横幅不构成 idle 排除条件）。
    #[test]
    fn codex_residual_update_banner_does_not_block_idle() {
        // 两轮同屏（idle 双读确认——C8 冒烟定案）：残留横幅 TITLE-only 不处置、
        // 不打断 idle 连击，第二读注入
        let screen = vec!["Update available".into(), "Ask Codex to do anything".into()];
        let d = deps(vec![screen.clone(), screen]);
        let out = run_pipeline(&d, &params("codex"));
        assert!(matches!(out.status, CreateStatus::WaitingMaterialize));
        assert!(out.keys_sent.is_empty());
    }

    /// claude 启动横幅 → 信任框序列（C8 冒烟实机定案）：横幅屏带 idle 锚
    /// （"? for shortcuts" 提示行）但瞬态——双读确认下横幅单读不注入，
    /// 信任框随至照常处置（红线键序 down+enter），idle 稳态两读后注入。
    #[test]
    fn claude_banner_idle_then_trust_disposes() {
        let d = deps(vec![
            // 横幅：idle 锚在场（单读不注入）
            vec![
                "▐▛███▛█   Claude Code v2.1.278".into(),
                "? for shortcuts".into(),
            ],
            // 信任框（危险默认 ❯ No, exit）
            vec![
                "Quick safety check: Is this a project you created or one you trust?".into(),
                "❯ No, exit".into(),
            ],
            // idle 稳态（两读确认）
            vec!["manual mode on · ? for shortcuts".into()],
            vec!["manual mode on · ? for shortcuts".into()],
        ]);
        let out = run_pipeline(&d, &params("claude"));
        assert!(matches!(out.status, CreateStatus::WaitingMaterialize));
        assert_eq!(out.keys_sent, vec!["down", "enter"]); // 红线键序不变
    }

    /// codex 兔维斯 hooks 审查框（C8 实机定案 + 用户在场裁决 2026-10-02）：
    /// **核验式自动信任**——hooks_trust_ok=true（调用方核验 hooks.json 全条目
    /// 我方）→ '2'（Trust all and continue，兔维斯 状态上报闭环）；false（混杂/
    /// 核验失败/非 codex）→ esc（屏面明示 esc skip——不信任只解锁，保守）。
    #[test]
    fn codex_hooks_dialog_verified_trusts_and_unverified_skips() {
        let hooks_screen = vec![
            "Hooks need review".into(),
            "8 hooks are new or changed.".into(),
            "› 1. Review hooks".into(),
            "2. Trust all and continue".into(),
            "3. Continue without trusting (hooks won't run)".into(),
            "enter confirm · esc skip".into(),
        ];
        // 核验通过 → '2' 选中 + enter 确认（C8 实机定案：数字键只移动高亮）→
        // 框清 → idle 双读 → 注入
        let mut p = params("codex");
        p.hooks_trust_ok = true;
        let d = deps(vec![
            hooks_screen.clone(),
            vec!["Ask Codex to do anything".into()],
            vec!["Ask Codex to do anything".into()],
        ]);
        let out = run_pipeline(&d, &p);
        assert!(matches!(out.status, CreateStatus::WaitingMaterialize));
        assert_eq!(out.keys_sent, vec!["2", "enter"]);
        assert_eq!(
            out.dialog_log,
            vec![(
                scenario::CREATE_HOOKS.to_string(),
                vec!["2".to_string(), "enter".to_string()]
            )]
        );
        // 核验失败（混杂/缺失）→ esc（不信任只解锁）
        let mut p2 = params("codex");
        p2.hooks_trust_ok = false;
        let d2 = deps(vec![
            hooks_screen.clone(),
            vec!["Ask Codex to do anything".into()],
            vec!["Ask Codex to do anything".into()],
        ]);
        let o2 = run_pipeline(&d2, &p2);
        assert!(matches!(o2.status, CreateStatus::WaitingMaterialize));
        assert_eq!(o2.keys_sent, vec!["esc"]);
    }

    /// 处置尝试上限（C5 评审 I1）：同一弹窗反复在场（键不生效的实机形态）最多处置
    /// 3 次 → dialog_stuck 终止——防无界发键与 C6 单飞额度永久占用。
    #[test]
    fn stuck_dialog_fails_after_max_attempts() {
        let screen = vec![
            "Update available".to_string(),
            "1. Update now (runs npm install -g @openai/codex)".to_string(),
            "2. Skip".to_string(),
        ];
        let d = deps((0..32).map(|_| screen.clone()).collect());
        let out = run_pipeline(&d, &params("codex"));
        assert!(matches!(
            out.status,
            CreateStatus::Failed { code, .. } if code == "dialog_stuck"
        ));
        assert_eq!(out.keys_sent, vec!["2", "2", "2"]); // 恰好 3 轮处置、各一发键
        assert_eq!(out.dialog_log.len(), 4); // 3 轮处置留痕 + 1 条超限空键序
    }
}
