// Hook 系统 — 事件注册 + 共享脚本 + 事件文件读取
// Claude Code: settings.json (PascalCase) / Codex CLI: hooks.json (PascalCase，
// F3 修正——0.155.x 解析要求 PascalCase 键) / Kimi Code: config.toml `[[hooks]]`
// (T2 接入，PascalCase 事件名 + command 直启 helper)

use log::{debug, info, warn};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::monitor::hook_listener;

/// Hook 脚本内容（从 stdin 读 JSON，写入事件文件）
/// **T8 处置申报**：bash 兜底脚本**不承载问答通道**——grep/sed 提取嵌套 tool_input
/// 不可靠（引号/转义多层嵌套无解析保证），按 kimi「helper 缺席跳过」同款口径：helper
/// 在场（claude 直启 / codex commandWindows / kimi 直启）才有问答卡；bash 兜底仅写
/// 事件名等基础字段（问答识别回落通道 B=端点扫描会话消息，见 remote/api.rs 端点注释）
const HOOK_SCRIPT: &str = r#"#!/bin/bash
# MultiAgents Manager 状态 Hook 脚本
# 从 stdin 读取 JSON，写入 ~/.tuvis/events/<session_id>.json
EVENTS_DIR="$HOME/.tuvis/events"
mkdir -p "$EVENTS_DIR"
INPUT=$(cat)
EVENT=$(echo "$INPUT" | grep -o '"hook_event_name"[[:space:]]*:[[:space:]]*"[^"]*"' | sed 's/.*"\([^"]*\)"$/\1/')
SESSION_ID=$(echo "$INPUT" | grep -o '"session_id"[[:space:]]*:[[:space:]]*"[^"]*"' | sed 's/.*"\([^"]*\)"$/\1/')
CWD=$(echo "$INPUT" | grep -o '"cwd"[[:space:]]*:[[:space:]]*"[^"]*"' | sed 's/.*"\([^"]*\)"$/\1/')
TS=$(date +%s)
LAST_EVENT_AT=$(date -u +%Y-%m-%dT%H:%M:%SZ)
# 事件以 session_id 为键（$PPID 在 claude 脱管 hook 进程里恒为 1，多会话互覆——
# 2026-09-12 第三轮探测 C2 实证；session_id 来自 stdin）。字符白名单外的值
# 直接丢弃（防路径注入；`.`/`/`/`\` 仍拒绝，无穿越面）。下划线为 kimi 形态
# （`session_<uuid>`，F8 实机取证）——helper 侧 session_id_allowed 同口径
# 同会话覆盖=保留最新状态
if printf '%s' "$SESSION_ID" | grep -qE '^[A-Za-z0-9_-]+$'; then
  TMP_FILE=$(mktemp "$EVENTS_DIR/.${SESSION_ID}.XXXXXX") || exit 1
  trap 'if [ -n "$TMP_FILE" ]; then rm -f "$TMP_FILE"; fi' EXIT
  printf '%s\n' "{\"event\":\"$EVENT\",\"session_id\":\"$SESSION_ID\",\"cwd\":\"$CWD\",\"ts\":$TS,\"last_event_at\":\"$LAST_EVENT_AT\"}" > "$TMP_FILE" || exit 1
  mv -f "$TMP_FILE" "$EVENTS_DIR/$SESSION_ID.json" || exit 1
  TMP_FILE=""
  trap - EXIT
fi
"#;

/// 确保 Hook 脚本和事件目录存在
pub fn ensure_hook_script() -> PathBuf {
    let mam_dir = dirs::home_dir().unwrap_or_default().join(".tuvis");
    let hooks_dir = mam_dir.join("hooks");
    // 事件目录与 helper 写侧同源（hook_listener::default_events_dir，TUVIS_HOME
    // debug 重定向同 connection.rs 先例）。bash 版脚本内部仍硬编码 $HOME——
    // Windows/正式链路已由原生 helper 承载（批次甲 T1），unix dev 重定向场景属
    // 已知边界（脚本目录 hooks/ 保持真实家目录，避免 unix 存量注册路径漂移）
    let events_dir = hook_listener::default_events_dir();
    let _ = fs::create_dir_all(&hooks_dir);
    let _ = fs::create_dir_all(&events_dir);

    let script_path = hooks_dir.join("status-hook.sh");
    // 无条件重写：脚本由应用托管，幂等重写保证升级后新脚本内容生效
    let _ = fs::write(&script_path, HOOK_SCRIPT);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(&script_path) {
            let mut perms = metadata.permissions();
            perms.set_mode(0o755);
            let _ = fs::set_permissions(&script_path, perms);
        }
    }
    // marker helper 安装（issue #43）：把与主程序同目录的 tuvis-marker 拷到 ~/.tuvis/bin/
    // 供 兔维斯 主进程跳转按需注入调用（window/win32.rs::inject_marker_on_demand）。
    // helper 未构建/未随包分发是合法状态——主进程检测不到即跳过注入，
    // 跳转链完整回落既有消歧层（零回归）。无条件覆盖保证升级后新版 helper 生效
    install_marker_helper();
    // hook 事件 helper 安装（批次甲 T1）：同一分发管道落盘 tuvis-hook-listener，
    // 供 hook 配置直启（零 shell 依赖，替代 bash 脚本）。缺失同样是合法状态——
    // 注册侧检测不到即回落 bash 形态命令（零回归）
    install_hook_listener_helper();
    script_path
}

/// 现存文件只有与本轮托管脚本逐字节一致，才算当前 shell hook 可用。
/// `ensure_hook_script` 的写入失败会保留旧文件；仅检查 exists 会把旧原地写脚本误报为覆盖。
fn hook_script_is_current_at(script_path: &Path) -> bool {
    fs::read_to_string(script_path).is_ok_and(|content| content == HOOK_SCRIPT)
}

/// helper 安装目标目录解析（纯函数）：home → `~/.tuvis/bin`
fn helper_install_dir(home: &std::path::Path) -> PathBuf {
    home.join(".tuvis").join("bin")
}

/// 拷贝 tuvis-marker helper 到 ~/.tuvis/bin/（存在才拷；返回目标路径）
fn install_marker_helper() -> Option<PathBuf> {
    install_helper_bin(&["tuvis-marker.exe", "tuvis-marker"])
}

/// tuvis-hook-listener helper 候选名（1A 单一事实源：install 分发与 probe 探测
/// 共用，禁止两处各写一份——将来加候选（如新平台变体）只改这里，两侧自动同步）
const HOOK_LISTENER_HELPER_NAMES: [&str; 2] = if cfg!(windows) {
    ["tuvis-hook-listener.exe", "tuvis-hook-listener"]
} else {
    ["tuvis-hook-listener", "tuvis-hook-listener.exe"]
};

/// 拷贝 tuvis-hook-listener helper 到 ~/.tuvis/bin/（批次甲 T1；返回目标路径）。
/// 未构建/未随包分发 → None（注册回落 bash 形态，零回归）
pub(crate) fn install_hook_listener_helper() -> Option<PathBuf> {
    install_helper_bin(&HOOK_LISTENER_HELPER_NAMES)
}

/// helper 分发入口（marker / hook-listener 共用核心）：从当前 exe 同目录拷候选名
/// 到 `~/.tuvis/bin/`（无条件覆盖，升级后新版 helper 生效）
fn install_helper_bin(names: &[&str]) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let src_dir = exe.parent()?.to_path_buf();
    let bin_dir = helper_install_dir(&dirs::home_dir()?);
    install_helper_from_to(&src_dir, &bin_dir, names)
}

/// src 侧存在候选判定（1A 单一事实源：install 拷贝循环与 probe 探测共用）：
/// 按候选序返回 src_dir 下真实在场的候选名。install 侧逐个尝试拷贝（失败继续
/// 下一个候选，行为不变）；probe 侧取首个存在者即「helper 在场」
fn existing_src_names<'a>(src_dir: &std::path::Path, names: &[&'a str]) -> Vec<&'a str> {
    names
        .iter()
        .copied()
        .filter(|n| src_dir.join(n).is_file())
        .collect()
}

/// dst 侧「已有安装副本回退」判定（1A 单一事实源：install 与 probe 共用）：
/// dst_dir 下首个存在候选的路径（回退语义见 install_helper_from_to 回退注释）
fn installed_copy_path(dst_dir: &std::path::Path, names: &[&str]) -> Option<PathBuf> {
    names
        .iter()
        .find(|n| dst_dir.join(n).is_file())
        .map(|n| dst_dir.join(n))
}

/// helper 安装路径解析 + 拷贝核心（tempdir 可测缝）：`names` 依序探测 src_dir 下
/// 候选（监听器优先当前平台的文件名），首个存在者拷到
/// dst_dir 同名（无条件覆盖；unix 补 0755）。存在性判定经 existing_src_names /
/// installed_copy_path（与 probe_helper_from_to 同源，两侧永不漂移）
fn install_helper_from_to(
    src_dir: &std::path::Path,
    dst_dir: &std::path::Path,
    names: &[&str],
) -> Option<PathBuf> {
    let _ = fs::create_dir_all(dst_dir);
    for name in existing_src_names(src_dir, names) {
        let dst = dst_dir.join(name);
        if fs::copy(src_dir.join(name), &dst).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(metadata) = fs::metadata(&dst) {
                    let mut perms = metadata.permissions();
                    perms.set_mode(0o755);
                    let _ = fs::set_permissions(&dst, perms);
                }
            }
            return Some(dst);
        }
    }
    // **已有安装副本回退**（2026-10-03 事故修复）：源目录没有候选（如无 feature 的
    // `cargo build` 不产出 helper exe——cargo clean 后必然发生）但 `~/.tuvis/bin/` 里
    // 躺着**先前安装的副本**时，返回该副本而非 None。返回 None 会让注册规格回落
    // bash 形态，启动注册把用户 settings 里**更丰富的 helper 条目原地改写成 bash**
    //（问答通道的 tool_name/tool_input 全丢——多选题误判审批卡的事故根因）。
    // 副本版本偏旧可接受：helper 的事件文件协议自 T8 起稳定，比 bash 兜底（零富
    // 字段）严格更优。
    installed_copy_path(dst_dir, names)
}

/// 无副作用探测 tuvis-hook-listener helper 是否可用（1A 信号健康度：区分
/// 「结构上装不了」与「注册失败」）。存在性判定与 install_helper_from_to 完全
/// 同源（共用 existing_src_names / installed_copy_path）：主程序同目录候选任一
/// 在场，或 `~/.tuvis/bin/` 已有安装副本 → true；两处皆无 → false——即
/// register_all_hooks 对 kimi「helper 缺席跳过注册」分支的同一口径，探测结论
/// 直接对应「kimi 未注册是否分发缺口」
pub(crate) fn probe_hook_listener_helper() -> bool {
    let Some(exe) = std::env::current_exe().ok() else {
        return false;
    };
    let Some(src_dir) = exe.parent() else {
        return false;
    };
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    probe_helper_from_to(
        src_dir,
        &helper_install_dir(&home),
        &HOOK_LISTENER_HELPER_NAMES,
    )
    .is_some()
}

/// probe 核心（tempdir 可测缝，纯读零写——不拷贝、不建目录）：判定同布局下
/// install_helper_from_to 的「存在性」——src_dir 下首个存在候选（返回 src 路径），
/// 或 dst_dir 已有安装副本（返回该副本路径）；两处皆无 → None。返回路径仅作
/// 测试断言锚点，调用方只关心 Some/None
fn probe_helper_from_to(
    src_dir: &std::path::Path,
    dst_dir: &std::path::Path,
    names: &[&str],
) -> Option<PathBuf> {
    existing_src_names(src_dir, names)
        .first()
        .map(|n| src_dir.join(n))
        .or_else(|| installed_copy_path(dst_dir, names))
}

/// Windows hook 命令：**正斜杠**路径，含空格才加引号。两层转义约束（第四轮实机
/// 验收实证）：① 引号在 claude 的 `powershell -Command "<command>"` 包装下破坏
/// 外层配对（SessionStart 报错根因）；② 裸反斜杠路径在 bash 端被当转义序列吃掉
/// （`C:\Users` → `C:Users`，exit=127 通道全断）。正斜杠两层皆安全（bash 原生
/// 接受、powershell 不转义），第四轮离线探针三层全通。含空格路径必须保引号
/// （已知残留：该形态下 SessionStart 报错可能复现，spec §3.4 边界）
fn quote_bash_command(path_str: &str) -> String {
    let normalized = path_str.replace('\\', "/");
    if normalized.contains(' ') {
        format!("bash \"{normalized}\"")
    } else {
        format!("bash {normalized}")
    }
}

/// 当前平台注册的 hook 命令（注册 / 核验 / 去重三处同源，单一事实源）
fn hook_command_for(script_path: &std::path::Path) -> String {
    let s = script_path.to_string_lossy().to_string();
    if cfg!(windows) {
        quote_bash_command(&s)
    } else {
        s
    }
}

/// helper 直启命令（批次甲 T1 零 shell 依赖）：正斜杠归一 + 含空格才加引号——
/// 与 quote_bash_command 同一套两层转义实证结论（claude 的 powershell -Command
/// 包装 / codex 直接 spawn 两层皆安全），去掉 bash 前缀。含空格路径的引号残留
/// 边界同 bash 形态（spec §3.4 已知残留，非本批处理面）
fn helper_command_for(helper_path: &std::path::Path) -> String {
    let normalized = helper_path.to_string_lossy().replace('\\', "/");
    if normalized.contains(' ') {
        format!("\"{normalized}\"")
    } else {
        normalized
    }
}

/// Hook 命令规格（T1 单一事实源：注册 / 核验 / 迁移三处同源）
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HookCommandSpec {
    /// 注册命令主体：claude `command` 字段；codex 的非 Windows 落地形态
    command: String,
    /// codex 官方 `commandWindows` 字段（Windows 直启覆盖，codex hook_config.rs
    /// L167 实证；直接 spawn 零 shell——issue #74 根因 2 的根治面）。claude 无此
    /// 字段 → None
    command_windows: Option<String>,
    /// helper 落盘绝对路径原文（我方条目判据 / 迁移标记用；bash 兜底形态 → None）
    helper_path: Option<String>,
}

/// 按工具构造命令规格（生产入口：平台语义取 cfg!(windows)；跨平台可测纯函数见
/// [`hook_command_spec_for_impl`])
fn hook_command_spec_for(
    tool_id: &str,
    script_path: &std::path::Path,
    helper_path: Option<&std::path::Path>,
) -> HookCommandSpec {
    hook_command_spec_for_impl(tool_id, script_path, helper_path, cfg!(windows))
}

/// 规格构造纯决策（`windows_semantics` 由生产入口传 `cfg!(windows)`，测试双平台
/// 语义均可显式驱动）：
/// - **claude + helper（跨平台）**：`command` 直启 helper（正斜杠归一 +
///   含空格引号，helper_command_for）。macOS 同走此形态（B2.1）：bash 兜底脚本
///   丢弃 `tool_name` / `tool_input` 富字段，`AskUserQuestion` 会被误判成裸审批；
///   helper 直启完整保留问答载荷。helper 缺席仍回落 bash 形态（开发态/异常缺包
///   的最低状态上报兜底，零回归）
/// - **codex + Windows + helper**：`command` 恒为 bash 形态（非 Windows 落地用，
///   unix 行为不变）；Windows 由官方 `commandWindows` 直启 helper
/// - **kimi + helper**（T2）：`command` 直启 helper（config.toml `[[hooks]]` 无
///   commandWindows 字段——官方仅 event/matcher/command/timeout 四字段，两平台
///   同一 command 落地；正斜杠归一 + 含空格引号与 helper_command_for 同一套实证）。
///   helper 缺席**不回落**：kimi 此前无 hook 通道，注册一条已知跑不起来的 bash
///   形态命令比不注册更糟（TUI 内钩子报错噪音）——调用方（register_all_hooks）对
///   helper 缺席直接跳过 kimi 注册，维持「无通道」原状即零回归
/// - **兜底**（非 Windows / helper 未随包分发 / 其余工具）：bash 形态、无覆盖字段
///   ——与 T1 前行为完全一致
fn hook_command_spec_for_impl(
    tool_id: &str,
    script_path: &std::path::Path,
    helper_path: Option<&std::path::Path>,
    windows_semantics: bool,
) -> HookCommandSpec {
    let bash_form = hook_command_for(script_path);
    let helper_str = helper_path.map(|p| p.to_string_lossy().to_string());
    match (tool_id, windows_semantics, helper_path) {
        // claude：helper 在场即直启（macOS 亦同，B2.1）；windows_semantics 不再
        // 参与决策，仅 codex 的 Windows 覆盖字段分支仍需要它
        ("claude", _, Some(h)) => HookCommandSpec {
            command: helper_command_for(h),
            command_windows: None,
            helper_path: helper_str,
        },
        ("codex", true, Some(h)) => HookCommandSpec {
            command: bash_form,
            command_windows: Some(helper_command_for(h)),
            helper_path: helper_str,
        },
        // kimi：[[hooks]] 无 commandWindows 字段，command 两平台同形（直启 helper）
        ("kimi", _, Some(h)) => HookCommandSpec {
            command: helper_command_for(h),
            command_windows: None,
            helper_path: helper_str,
        },
        _ => HookCommandSpec {
            command: bash_form,
            command_windows: None,
            helper_path: None,
        },
    }
}

/// 我方条目判据标记集：脚本绝对路径 + helper 落盘路径，各配正反斜杠双形态（F3
/// 双形态判据的 helper 扩展——历史条目可能以任一路径、任一斜杠形态在册）；外加
/// helper 文件名标记（T2）：helper 换位升级时旧条目 command 只含旧路径，与新规格
/// 无前缀交集——claude/kimi 的 command **就是** helper 路径（无脚本路径兜底），
/// codex 的 Windows 覆盖字段同理，靠文件名仍认得出我方条目，迁移才不会退化成
/// 追加双条目。语义安全面：含该文件名的命令本就是在调我们的 helper，视为我方
/// 条目（刷新到当前路径）正是期望行为
fn ours_markers(script_path_str: &str, spec: &HookCommandSpec) -> Vec<String> {
    let mut markers = vec![
        script_path_str.to_string(),
        script_path_str.replace('\\', "/"),
    ];
    if let Some(hp) = &spec.helper_path {
        markers.push(hp.clone());
        markers.push(hp.replace('\\', "/"));
        if let Some(name) = std::path::Path::new(hp)
            .file_name()
            .and_then(|n| n.to_str())
        {
            if !name.is_empty() {
                markers.push(name.to_string());
            }
        }
    }
    // **改名前版本的孤儿条目迁移标记**（2026-10-10 实机）：rebrand（.mam→.tuvis）
    // 之前注册的条目指向 `~/.mam/` 老家 + 老监听器名 `mam-hook-listener.exe`——
    // 新版本按新路径认不出它们是自家的，迁移步跳过 → 孤儿条目永远指向不存在的
    // 文件，每次工具调用报 hook error 且问题通道（富事件）静默失效。老家路径与
    // 老监听器名也认作自家，让迁移步把它们原地改写成新规格。`contains` 语义下
    // 新命令（tuvis-hook-listener.exe）不含这些片段，无误伤。
    markers.extend([
        ".mam/hooks/status-hook.sh".to_string(),
        ".mam/bin/mam-hook-listener.exe".to_string(),
        "mam-hook-listener.exe".to_string(),
    ]);
    markers
}

/// 条目命令是否 兔维斯 注册（含任一标记即算——`contains` 语义与 F3 迁移判据同源）
fn command_is_ours(command: &str, markers: &[String]) -> bool {
    markers.iter().any(|m| command.contains(m.as_str()))
}

/// F3 旧键迁移纯函数（PascalCase 注册形态专用；跨平台可测）：把 event（如 "Stop"）
/// 的首字母小写旧键（"stop"）从 hooks 配置移除——**仅当旧键全部条目都是 兔维斯 注册**
/// （每条 command 命中我方标记集 [`ours_markers`]：脚本路径/helper 路径 × 正反斜杠
/// 双形态）；混有用户条目 → 保守不动（codex 对未知键不触发，残留无害）。旧键不
/// 存在 → false。返回 true 表示发生了移除（计入 migrated 保证纯迁移场景也持久化）。
fn remove_legacy_camel_key(
    hooks_obj: &mut serde_json::Map<String, serde_json::Value>,
    event: &str,
    markers: &[String],
) -> bool {
    let legacy: String = {
        let mut chars = event.chars();
        match chars.next() {
            Some(first) => first.to_lowercase().chain(chars).collect::<String>(),
            None => return false,
        }
    };
    if legacy == event {
        return false; // 本就全小写的事件名无 twins（防御）
    }
    let all_ours = hooks_obj
        .get(&legacy)
        .and_then(|v| v.as_array())
        .map(|arr| {
            !arr.is_empty()
                && arr.iter().all(|entry| {
                    entry
                        .get("hooks")
                        .and_then(|h| h.as_array())
                        .map(|cmds| {
                            !cmds.is_empty()
                                && cmds.iter().all(|h| {
                                    h.get("command")
                                        .and_then(|c| c.as_str())
                                        .map(|s| command_is_ours(s, markers))
                                        .unwrap_or(false)
                                })
                        })
                        .unwrap_or(false)
                })
        });
    if all_ours == Some(true) {
        hooks_obj.remove(&legacy).is_some()
    } else {
        false
    }
}

/// 启动核验判据（纯函数，跨平台可测）：**每个期望事件的我方条目恰好一条且已等于
/// 当前规格**——matcher 符合期望、（claude/kimi）command 等于规格命令、（codex）
/// commandWindows 等于规格覆盖。键形态核验是 F3 存量迁移的可达性前提；
/// commandWindows 核验是 T1 存量迁移的可达性前提；**我方条目数核验（2026-09-24）
/// 是双注册残留收敛的可达性前提**——旧判据只查「规格命令是否在文件某处出现」，
/// helper 条目在场即判已核验，与 helper 并存的旧 bash 条目（同为我方标记）就永远
/// 不进注册路径：两 hook 同事件双触发、双写同一事件文件，bash 兜底只写基础字段且
/// 后写覆盖 helper 的富载荷（`tool_name`/`tool_input` 丢失 → claude AUQ 被误判成
/// 审批，取证见 `research/refs/phase2-消息注入/2026-09-24-claude多选多题键序-用户
/// 实机取证.md` 关联根因）。判据从字符串级升级为 JSON 解析级（注册文件恒为本
/// 注册器/官方工具产出的 pretty JSON）。
fn hooks_file_verified(
    content: &str,
    script_path_str: &str,
    spec: &HookCommandSpec,
    events: &[&str],
    is_pascal_case: bool,
    matchers: &[(&str, &str)],
) -> bool {
    let Ok(config) = serde_json::from_str::<serde_json::Value>(content) else {
        return false;
    };
    let Some(hooks) = config.get("hooks") else {
        return false;
    };
    let markers = ours_markers(script_path_str, spec);
    events.iter().all(|e| {
        let key = if is_pascal_case {
            (*e).to_string()
        } else {
            let mut chars = e.chars();
            match chars.next() {
                Some(first) => first.to_lowercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        };
        let expected_matcher = matchers
            .iter()
            .find(|(ev, _)| *ev == *e)
            .map(|(_, m)| *m)
            .unwrap_or("");
        event_hooks_converged(hooks, &key, &markers, spec, expected_matcher)
    })
}

/// 单事件的「我方条目收敛」判据（核验侧纯函数）：该事件下我方条目（条目内任一
/// command 命中标记集）**恰好一条**，且该条目 matcher 符合期望（缺 matcher 字段按
/// 空串——注册器产出的条目恒带 matcher，历史/官方文件可能缺省）、其内**所有我方
/// command 及 codex 的 commandWindows** 等于当前规格。多于一条 = 双注册残留；
/// 一条但形态旧 = 待迁移；零条 = 待追加——三种形态都判未核验，注册路径保持可达。
fn event_hooks_converged(
    hooks: &serde_json::Value,
    event_key: &str,
    markers: &[String],
    spec: &HookCommandSpec,
    expected_matcher: &str,
) -> bool {
    let Some(arr) = hooks.get(event_key).and_then(|v| v.as_array()) else {
        return false;
    };
    let mut ours_entries = 0usize;
    let mut converged = false;
    for entry in arr {
        let Some(cmds) = entry.get("hooks").and_then(|h| h.as_array()) else {
            continue;
        };
        let has_ours = cmds.iter().any(|h| hook_command_is_ours(h, markers));
        if !has_ours {
            continue;
        }
        ours_entries += 1;
        let matcher_ok =
            entry.get("matcher").and_then(|m| m.as_str()).unwrap_or("") == expected_matcher;
        let cmds_ok = cmds
            .iter()
            .all(|h| hook_command_matches_spec(h, markers, spec));
        if matcher_ok && cmds_ok {
            converged = true;
        }
    }
    ours_entries == 1 && converged
}

/// 单个 hook 命令对象是否 兔维斯 注册（command 命中我方标记集）
fn hook_command_is_ours(h: &serde_json::Value, markers: &[String]) -> bool {
    h.get("command")
        .and_then(|c| c.as_str())
        .map(|s| command_is_ours(s, markers))
        .unwrap_or(false)
}

/// 单个 hook 命令对象是否已等于当前规格：非我方命令（用户自己的）不判过；
/// 我方 command 必须相等，且（spec 有 Windows 覆盖时）commandWindows 必须在场且相等
fn hook_command_matches_spec(
    h: &serde_json::Value,
    markers: &[String],
    spec: &HookCommandSpec,
) -> bool {
    let Some(c) = h.get("command").and_then(|c| c.as_str()) else {
        return true; // 无 command 字段的条目不是我们产出的命令，交给用户语义
    };
    if !command_is_ours(c, markers) {
        return true; // 用户命令混在我方条目内：不判（注册侧也只动我方命令）
    }
    if c != spec.command {
        return false;
    }
    match (
        &spec.command_windows,
        h.get("commandWindows").and_then(|w| w.as_str()),
    ) {
        (Some(want), Some(cur)) => cur == want,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// 用户 hook 配置文件的**读入 + UTF-8 BOM 剥离**（2026-10-11 评审 Important 2）：
/// Windows 编辑器（Notepad/部分 PowerShell `Out-File`）写出的文件带
/// `EF BB BF` 前缀——`serde_json::from_str`/`toml_edit::parse` 都不剥，
/// 直接「解析配置文件失败: expected value at line 1 column 1」（2026-10-10
/// 22:16 实机：codex hooks.json 带 BOM → 每次启动注册失败）。四个用户配置
/// 读取点（JSON 注册 / TOML 注册 / 核验 / 诊断）统一走本函数；自家事件文件
/// 不经此（写入方无 BOM 面）。
pub(crate) fn read_user_config_text(path: &std::path::Path) -> std::io::Result<String> {
    Ok(std::fs::read_to_string(path)?
        .trim_start_matches('\u{feff}')
        .to_string())
}

/// 为指定工具注册 Hook（生产入口：脚本落盘 + helper 安装 + 命令规格注入核心）。
/// `spec` 由调用方按工具构造（[`hook_command_spec_for`]）——claude/codex 的命令
/// 形态不同（command 直启 vs commandWindows 覆盖），规格单一事实源避免注册/核验/
/// 迁移三处口径漂移。`matchers` 为 (事件名, matcher) 对（T2：claude Notification
/// → permission_prompt；无 matcher 的事件传 `&[]`）。
pub(crate) fn register_hooks_for_tool(
    config_path: &std::path::Path,
    events: &[&str],
    is_pascal_case: bool,
    spec: &HookCommandSpec,
    matchers: &[(&str, &str)],
) -> Result<(), String> {
    let script_path = ensure_hook_script();
    let script_path_str = script_path.to_string_lossy().to_string();
    register_hooks_in_file(
        config_path,
        events,
        is_pascal_case,
        &script_path_str,
        spec,
        matchers,
    )
    .map(|_| ())
}

/// 注册核心（tempfile 可测缝：脚本路径/命令规格显式注入，零接触真实 ~/.tuvis）。
/// 返回 (新增条目数, 迁移条目数)。
fn register_hooks_in_file(
    config_path: &std::path::Path,
    events: &[&str],
    is_pascal_case: bool,
    script_path_str: &str,
    spec: &HookCommandSpec,
    matchers: &[(&str, &str)],
) -> Result<(usize, usize), String> {
    // 读取现有配置（不存在则创建空对象）
    let existing = read_user_config_text(config_path).unwrap_or_else(|_| "{}".to_string());
    let mut config: serde_json::Value = serde_json::from_str(&existing)
        .map_err(|e| format!("HOOKS_PARSE_JSON: 解析配置文件失败: {}", e))?;

    // 确保 hooks 对象存在
    if config.get("hooks").is_none() {
        config["hooks"] = serde_json::json!({});
    }
    let hooks = config.get_mut("hooks").ok_or("hooks 字段不存在")?;
    let hooks_obj = hooks.as_object_mut().ok_or("hooks 字段不是对象")?;

    let markers = ours_markers(script_path_str, spec);
    let mut added = 0;
    // 原地迁移的旧条目计数（处）：仅用于成功日志区分「新注册」与「迁移」，
    // 不改变控制流语义（0 ⇔ 原来的 migrated_any=false）
    let mut migrated = 0usize;
    for &event in events {
        let event_name = if is_pascal_case {
            event.to_string()
        } else {
            // PascalCase → camelCase: 首字母小写
            let mut chars = event.chars();
            match chars.next() {
                Some(first) => first.to_lowercase().chain(chars).collect::<String>(),
                None => continue,
            }
        };
        // T2：该事件的期望 matcher（无 → 空，与现行形态一致——注册条目恒带
        // matcher 字段，claude/codex 官方形态均如此）
        let expected_matcher = matchers
            .iter()
            .find(|(ev, _)| *ev == event)
            .map(|(_, m)| *m)
            .unwrap_or("");

        // 已注册检测 + 旧形态迁移：条目 command 命中我方标记集（脚本路径/helper
        // 路径 × 正反斜杠，[`command_is_ours`]）即视为我们注册的。与当前命令一致
        // 且 Windows 覆盖字段齐备 → 跳过；形态旧（如 bash 脚本命令、缺
        // commandWindows）→ 原地改写为当前规格（追加会造成双写事件且旧条目继续
        // 触发报错）
        let mut already = false;
        let mut migrated_this_event = 0usize;

        // F3 旧键迁移（仅 PascalCase 注册形态；codex hook_event_case CamelCase→
        // PascalCase 存量修正，2026-09-20）：旧注册把 兔维斯 条目写在首字母小写键下
        // （如 "stop"），codex 0.155.x 只认 PascalCase 键——旧键永不触发但残留
        // 文件。移除判据见 [`remove_legacy_camel_key`]。
        // 跨键移除只计入迁移日志（migrated），**不参与下方 skip 守卫**：旧键条目
        // 已删除、新键可能尚不存在（纯存量 camelCase 文件），必须走下方追加建键
        // ——共用计数会把纯存量文件迁成空 {"hooks":{}}（复评 P1-1，2026-09-20）
        let legacy_removed = is_pascal_case && remove_legacy_camel_key(hooks_obj, event, &markers);
        if let Some(arr) = hooks_obj
            .get_mut(&event_name)
            .and_then(|v| v.as_array_mut())
        {
            for entry in arr.iter_mut() {
                // T2 matcher 迁移（独立借用域，先于 cmds 可变借用）：我方条目
                // （command 命中标记集）的条目级 matcher 与期望不符（历史空
                // matcher / 漂移）→ 原地改写。判据与 command 迁移同源：只动我方
                // 条目，用户条目（含其 matcher 语义）永不触碰
                let matcher_fixed = {
                    let has_ours = entry
                        .get("hooks")
                        .and_then(|h| h.as_array())
                        .is_some_and(|cmds| cmds.iter().any(|h| hook_command_is_ours(h, &markers)));
                    if has_ours
                        && entry.get("matcher").and_then(|m| m.as_str()) != Some(expected_matcher)
                    {
                        entry["matcher"] = serde_json::json!(expected_matcher);
                        true
                    } else {
                        false
                    }
                };
                migrated_this_event += usize::from(matcher_fixed);
                let Some(cmds) = entry.get_mut("hooks").and_then(|h| h.as_array_mut()) else {
                    continue;
                };
                for h in cmds.iter_mut() {
                    let Some(c) = h
                        .get("command")
                        .and_then(|c| c.as_str())
                        .map(|s| s.to_string())
                    else {
                        continue;
                    };
                    // 用户自己的 hook 条目，不动
                    if !command_is_ours(&c, &markers) {
                        continue;
                    }
                    let cmd_ok = c == spec.command;
                    // commandWindows 期望形态比对：spec 无覆盖 → 不强求（unix 上
                    // 该字段惰性，历史残留无害不折腾）；spec 有覆盖 → 必须在场且
                    // 一致（缺失/旧值都算未迁移——T1 bash→helper 迁移的主形态）
                    let win_ok = match (
                        &spec.command_windows,
                        h.get("commandWindows").and_then(|w| w.as_str()),
                    ) {
                        (Some(want), Some(cur)) => cur == want,
                        (Some(_), None) => false,
                        (None, _) => true,
                    };
                    if cmd_ok && win_ok {
                        already = true;
                        continue;
                    }
                    if !cmd_ok {
                        h["command"] = serde_json::json!(spec.command);
                        migrated_this_event += 1;
                    }
                    if !win_ok {
                        if let Some(want) = &spec.command_windows {
                            h["commandWindows"] = serde_json::json!(want);
                        }
                        migrated_this_event += 1;
                    }
                }
            }
        }
        // 2026-09-24 双注册残留收敛（先于 skip 守卫与计数汇总）：同一事件下我方
        // **命令**只保留一条（第一条——上方迁移段已把它改写为当前规格），其余条目
        // 内的我方命令移除、被掏空的条目整条删除——双条目会让两个 hook 同事件双
        // 触发并双写同一事件文件，bash 兜底只写基础字段且后写覆盖 helper 的富载荷
        // （tool_name/tool_input 丢失 = claude AUQ 被误判审批的根因，取证见
        // 2026-09-24-claude多选多题键序-用户实机取证）。用户命令永不触碰。
        let pruned = prune_extra_ours_entries(hooks_obj.get_mut(&event_name), &markers);
        migrated_this_event += pruned;
        migrated += migrated_this_event + usize::from(legacy_removed);
        // 已注册或本轮完成原地迁移：条目已等于当前规格，再追加会产生同命令重复
        // 条目（同事件双触发、双写事件），直接进入下一事件；持久化由 migrated 计数保证
        if already || migrated_this_event > 0 {
            debug!("Hook 已注册/已迁移: {}", event_name);
            continue;
        }

        // 合并式追加：用户已有同事件 hooks 时保留其条目，仅追加我们的（不整组替换）
        let mut handler = serde_json::json!({ "type": "command", "command": &spec.command });
        if let Some(want) = &spec.command_windows {
            handler["commandWindows"] = serde_json::json!(want);
        }
        // T2：注册不得带 async（红线 3——codex 跳过 async 钩子；本注册器从未产出
        // 该字段，此注释为红线锚点）。matcher 按事件期望落字段（官方形态
        // `{"Notification":[{"matcher":"permission_prompt","hooks":[...]}]}`）
        let our_entry = serde_json::json!({
            "matcher": expected_matcher,
            "hooks": [handler]
        });
        match hooks_obj.get_mut(&event_name) {
            Some(arr) if arr.is_array() => {
                arr.as_array_mut().unwrap().push(our_entry);
            }
            _ => {
                hooks_obj.insert(event_name, serde_json::json!([our_entry]));
            }
        }
        added += 1;
    }

    if added > 0 || migrated > 0 {
        // 创建备份（防止写入失败导致配置丢失）
        if config_path.exists() {
            let backup = config_path.with_extension("json.bak");
            let _ = fs::copy(config_path, &backup);
        }
        let pretty = serde_json::to_string_pretty(&config)
            .map_err(|e| format!("HOOKS_SERIALIZE: 序列化配置失败: {}", e))?;
        crate::linker::write_config_locked(config_path, &pretty)
            .map_err(|e| format!("HOOKS_WRITE_FAIL: 写入配置文件失败: {}", e))?;
        // 仅迁移（added=0）时「已注册 0 个」有误导：日志区分迁移条目数
        if migrated > 0 {
            info!(
                "已注册 {} 个 Hook（迁移旧条目 {} 处）到 {:?}",
                added, migrated, config_path
            );
        } else {
            info!("已注册 {} 个 Hook 到 {:?}", added, config_path);
        }
    }

    Ok((added, migrated))
}

/// 同一事件下「我方命令多于一条」的收敛（注册侧，2026-09-24）：跨全部条目**只保留
/// 第一条我方命令**（迁移段已把它改写为当前规格），其余我方命令逐一移除；条目被
/// 掏空（hooks 数组为空）则整条移除。返回移除的我方命令数（0 = 无残留）。
/// 用户命令（不命中标记集）永不触碰；混合条目只掏我方命令、用户命令原地保留。
///
/// 实机形态（claude settings.json，2026-09-23 取证）：每个事件下 helper 条目与
/// 旧 bash 兜底条目**并存**——两者同触发、写同一事件文件，bash 后写覆盖 helper 的
/// 富载荷（无 tool_name/tool_input），问答通道因此整体失效。本函数与
/// [`hooks_file_verified`] 的「我方条目恰好一条」判据配套：核验发现残留 → 注册
/// 路径进来 → 迁移改写 + 本函数收敛 → 下次核验通过。
fn prune_extra_ours_entries(arr: Option<&mut serde_json::Value>, markers: &[String]) -> usize {
    let Some(arr) = arr.and_then(|v| v.as_array_mut()) else {
        return 0;
    };
    let mut seen_ours = false;
    let mut pruned = 0usize;
    let mut empty_entries: Vec<usize> = Vec::new();
    for (idx, entry) in arr.iter_mut().enumerate() {
        let Some(cmds) = entry.get_mut("hooks").and_then(|h| h.as_array_mut()) else {
            continue;
        };
        let before = cmds.len();
        cmds.retain(|h| {
            if !hook_command_is_ours(h, markers) {
                return true; // 用户命令保留
            }
            if !seen_ours {
                seen_ours = true;
                return true; // 全事件第一条我方命令保留
            }
            false // 其余我方命令移除（含同条目内的重复形态）
        });
        pruned += before - cmds.len();
        if before > 0 && cmds.is_empty() {
            empty_entries.push(idx);
        }
    }
    for idx in empty_entries.into_iter().rev() {
        arr.remove(idx);
    }
    pruned
}

/// kimi hooks 注册（T2 接入，config.toml `[[hooks]]` 数组表）：事件名 PascalCase
/// 原样写入（kimi 无大小写变形），command 直启 helper（[[hooks]] 无 commandWindows
/// 字段，两平台同形）。**helper 必须在场**——调用方保证（register_all_hooks 对
/// helper 缺席跳过 kimi，见 hook_command_spec_for_impl kimi 分支注释）。
pub(crate) fn register_kimi_hooks_for_tool(
    config_path: &std::path::Path,
    events: &[&str],
    spec: &HookCommandSpec,
) -> Result<(), String> {
    let script_path = ensure_hook_script();
    let script_path_str = script_path.to_string_lossy().to_string();
    register_kimi_hooks_in_file(config_path, events, &script_path_str, spec).map(|_| ())
}

/// kimi 注册核心（tempfile 可测缝）。判据与 JSON 路径同构：条目 command 命中我方
/// 标记集（[`ours_markers`]）即视为我方条目——command 与当前规格一致 → 跳过；
/// 漂移（helper 换位升级）→ 原地改写不追加；用户条目永不触碰。返回 (新增, 迁移)。
/// kimi 此前无 hook 通道 → 无存量 bash 迁移面（issue #74 / T2 任务书）
fn register_kimi_hooks_in_file(
    config_path: &std::path::Path,
    events: &[&str],
    script_path_str: &str,
    spec: &HookCommandSpec,
) -> Result<(usize, usize), String> {
    // toml_edit 保注释保格式（codex config.toml MCP 写链同款先例，services/mcp）
    let content = read_user_config_text(config_path).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = content
        .parse()
        .map_err(|e| format!("MCP_PARSE_TOML: 解析 TOML 失败: {}", e))?;
    if doc.get("hooks").is_none() {
        doc["hooks"] = toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new());
    }
    let aot = doc["hooks"]
        .as_array_of_tables_mut()
        .ok_or("hooks 段不是 [[hooks]] 数组表")?;

    let markers = ours_markers(script_path_str, spec);
    let mut added = 0usize;
    let mut migrated = 0usize;
    // 事件 → 本轮是否已见我方条目（条目在场的决定依据）
    let mut present: Vec<bool> = vec![false; events.len()];

    for table in aot.iter_mut() {
        let cmd = table
            .get("command")
            .and_then(|i| i.as_str())
            .unwrap_or_default();
        if !command_is_ours(cmd, &markers) {
            continue; // 用户条目不动
        }
        let Some(ev) = table.get("event").and_then(|i| i.as_str()) else {
            continue;
        };
        if let Some(idx) = events.iter().position(|e| *e == ev) {
            present[idx] = true;
            if cmd != spec.command {
                // helper 路径漂移（升级换位）：原地刷新，不产生双条目
                table["command"] = toml_edit::value(&spec.command);
                migrated += 1;
            }
        }
        // 我方条目但事件不在注册清单（历史遗留）→ 保守保留，行为与 JSON 路径一致
    }
    for (idx, &event) in events.iter().enumerate() {
        if present[idx] {
            continue;
        }
        let mut table = toml_edit::Table::new();
        // 官方 [[hooks]] 仅 event/matcher/command/timeout 四字段；审批事件无需
        // matcher 过滤，timeout 沿官方默认（helper 毫秒级完成，红线 2 下无超时面）
        table["event"] = toml_edit::value(event);
        table["command"] = toml_edit::value(&spec.command);
        aot.push(table);
        added += 1;
    }

    if added > 0 || migrated > 0 {
        if config_path.exists() {
            let backup = config_path.with_extension("toml.bak");
            let _ = fs::copy(config_path, &backup);
        }
        crate::linker::write_config_locked(config_path, &doc.to_string())
            .map_err(|e| format!("HOOKS_WRITE_FAIL: 写入配置文件失败: {}", e))?;
        if migrated > 0 {
            info!(
                "已注册 {} 个 Hook（迁移旧条目 {} 处）到 {:?}",
                added, migrated, config_path
            );
        } else {
            info!("已注册 {} 个 Hook 到 {:?}", added, config_path);
        }
    }

    Ok((added, migrated))
}

/// kimi hooks 启动核验（TOML 版 hooks_file_verified）：全部期望事件均有「event 命中
/// 且 command 等于当前规格」的我方条目才算核验通过（任一漂移 → 走注册修复）
fn hooks_toml_verified(content: &str, spec_command: &str, events: &[&str]) -> bool {
    let doc: toml_edit::DocumentMut = match content.parse() {
        Ok(d) => d,
        Err(_) => return false,
    };
    let Some(aot) = doc.get("hooks").and_then(|i| i.as_array_of_tables()) else {
        return false;
    };
    events.iter().all(|e| {
        aot.iter().any(|t| {
            t.get("event").and_then(|i| i.as_str()) == Some(*e)
                && t.get("command").and_then(|i| i.as_str()) == Some(spec_command)
        })
    })
}

#[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
pub(crate) mod approval;

/// Antigravity 独立命名处理器标识（用于 `~/.gemini/config/hooks.json` 合并/幂等去重/卸载）。
pub const ANTIGRAVITY_HOOK_HANDLER_NAME: &str = "tuvis-antigravity-observer";

/// Antigravity Hook 合并安装结果统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntigravityHookInstallResult {
    pub added: usize,
    pub updated: usize,
}

/// Antigravity hooks.json 路径：`<home>/.gemini/config/hooks.json`。
pub(crate) fn antigravity_hooks_config_path(home: &Path) -> PathBuf {
    home.join(".gemini").join("config").join("hooks.json")
}

/// 路径归一化比较（统一正斜杠，兼容 Windows 反斜杠和引号包裹形态）。
pub(crate) fn normalize_hook_cmd_path(raw: &str) -> String {
    raw.trim().trim_matches('"').replace('\\', "/")
}

/// 工具事件使用 `{ "matcher": ".*", "hooks": [ { "name": ..., "command": ... } ] }` 嵌套结构。
fn is_antigravity_tool_event(event: &str) -> bool {
    matches!(event, "PostToolUse" | "PreToolUse")
}

/// 默认工具事件 matcher。
const ANTIGRAVITY_TOOL_MATCHER: &str = ".*";

/// 校验命令字符串是否严格归属我方指定的 `tuvis-hook-listener` helper 路径。
fn antigravity_command_matches_helper(cmd: &str, helper_path: &Path) -> bool {
    let actual = normalize_hook_cmd_path(cmd);
    let expected = normalize_hook_cmd_path(&helper_path.to_string_lossy());
    !expected.is_empty() && actual == expected
}

fn is_our_antigravity_handler(item: &serde_json::Value, helper_path: &Path) -> bool {
    let name_match =
        item.get("name").and_then(|v| v.as_str()) == Some(ANTIGRAVITY_HOOK_HANDLER_NAME);
    let cmd_match = item
        .get("command")
        .and_then(|v| v.as_str())
        .is_some_and(|c| antigravity_command_matches_helper(c, helper_path));
    name_match && cmd_match
}

/// 读取并解析 `hooks.json`；复用 `read_user_config_text` 剥离 UTF-8 BOM；
/// 文件不存在返回空对象 `{}`，非法 JSON 严格返回 Err（拒绝覆盖）。
fn load_antigravity_hooks_json(config_path: &Path) -> Result<serde_json::Value, String> {
    if !config_path.exists() {
        return Ok(serde_json::json!({}));
    }
    let content = read_user_config_text(config_path)
        .map_err(|e| format!("HOOKS_READ_FAIL: 读取 Antigravity hooks.json 失败: {e}"))?;
    if content.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    let doc: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
        format!("HOOKS_PARSE_JSON: Antigravity hooks.json 非法 JSON，拒绝覆盖: {e}")
    })?;
    if !doc.is_object() {
        return Err("HOOKS_PARSE_JSON: Antigravity hooks.json 根节点必须是对象，拒绝覆盖".into());
    }
    Ok(doc)
}

/// Antigravity Hook 幂等合并注册（隔离文件可测）：
/// - 默认安全红线（H3）：拒绝注册 `PreToolUse`；
/// - 非工具事件保持扁平 `{ "name", "command" }`；
/// - 工具事件（`PostToolUse`）使用 `{ "matcher": ".*", "hooks": [ { "name", "command" } ] }` 嵌套结构；
/// - 保留用户原有键、用户自定义及插件处理器；
/// - 按独立命名 `ANTIGRAVITY_HOOK_HANDLER_NAME` 与命令路径归属去重，重复安装不产生重复条目；
/// - 非法 JSON 原文件拒绝覆盖。
struct HooksLock(std::fs::File);
impl Drop for HooksLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

/// 所有本方 Antigravity Hook 写入（CAS/普通注册/卸载/恢复）共用同一把旁路锁。
fn lock_hooks_bypass(path: &Path) -> Result<HooksLock, String> {
    let file = open_hooks_lock(path)?;
    fs2::FileExt::lock_exclusive(&file)
        .map_err(|e| format!("HOOKS_LOCK_FAIL: 锁定 Hook 配置失败: {e}"))?;
    Ok(HooksLock(file))
}

fn open_hooks_lock(path: &Path) -> Result<fs::File, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("HOOKS_MKDIR_FAIL: 创建 Hook 配置目录失败: {e}"))?;
    }
    let lock_path = path.with_extension("json.tuvis-cas.lock");
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let file = options
        .open(&lock_path)
        .map_err(|e| format!("HOOKS_LOCK_OPEN_FAIL: 打开 Hook 配置锁文件失败: {e}"))?;
    if !file.metadata().is_ok_and(|m| m.is_file()) || hooks_file_identity(&file).is_none() {
        return Err("HOOKS_LOCK_FAIL: 非普通文件".into());
    }
    Ok(file)
}

#[cfg(any(test, windows))]
fn windows_hooks_identity(ok: bool, tuple: (u64, u64), links: u32) -> Option<(u64, u64)> {
    (ok && links == 1 && tuple.0 != 0 && tuple.1 != 0).then_some(tuple)
}

fn hooks_file_identity(file: &fs::File) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().ok()?;
        (meta.is_file() && meta.nlink() == 1).then_some((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file 句柄有效，info 为已分配输出结构。
        let ok =
            unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.is_ok();
        let tuple = (
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        );
        windows_hooks_identity(
            ok && info.dwFileAttributes & 0x400 == 0,
            tuple,
            info.nNumberOfLinks,
        )
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

struct HooksSnapshot {
    raw: String,
    value: serde_json::Value,
    identity: Option<(u64, u64)>,
}

fn open_hooks_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    options.open(path)
}

/// 同一句柄完成普通文件验证、大小上限与内容/身份读取。
fn read_hooks_snapshot(path: &Path) -> Result<HooksSnapshot, String> {
    use std::io::Read;
    let file = match open_hooks_file(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HooksSnapshot {
                raw: String::new(),
                value: serde_json::json!({}),
                identity: None,
            });
        }
        Err(e) => return Err(format!("HOOKS_READ_FAIL: 打开 hooks.json 失败: {e}")),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("HOOKS_STAT_FAIL: 获取 hooks.json 文件属性失败: {e}"))?;
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return Err("HOOKS_READ_FAIL: hooks.json 不是普通文件或超过上限".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err("HOOKS_READ_FAIL: 拒绝多链接配置".into());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err("HOOKS_READ_FAIL: 拒绝重解析点".into());
        }
    }
    let identity = hooks_file_identity(&file);
    #[cfg(windows)]
    if identity.is_none() {
        return Err("HOOKS_READ_FAIL: 文件身份或链接数不符".into());
    }
    let mut raw = String::new();
    file.take(4 * 1024 * 1024 + 1)
        .read_to_string(&mut raw)
        .map_err(|e| format!("HOOKS_READ_FAIL: 读取 hooks.json 失败: {e}"))?;
    if raw.len() > 4 * 1024 * 1024 {
        return Err("HOOKS_READ_FAIL: hooks.json 超过上限".into());
    }
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let value = if trimmed.trim().is_empty() {
        serde_json::json!({})
    } else {
        let v: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("HOOKS_PARSE_JSON: 解析 hooks.json 失败: {e}"))?;
        if !v.is_object() {
            return Err(
                "HOOKS_PARSE_JSON: Antigravity hooks.json 根节点必须是对象，拒绝覆盖".into(),
            );
        }
        v
    };
    Ok(HooksSnapshot {
        value,
        identity,
        raw,
    })
}

/// 调用方必须已持有旁路锁；以同句柄身份与内容双重复核后原子替换。
fn commit_hooks_cas(
    path: &Path,
    before: &serde_json::Value,
    content: &str,
    initial_identity: Option<(u64, u64)>,
    initial_raw: &str,
) -> Result<(), String> {
    let stage = stage_hooks(path, content, rand::random())?;
    stage.publish(path, before, initial_identity, initial_raw)
}

// 操作在同一个目录完成。发布者始终持有暂存文件句柄和旁路锁。
struct HooksStage {
    tmp: PathBuf,
    file: fs::File,
}

fn stage_hooks(path: &Path, content: &str, tag: u128) -> Result<HooksStage, String> {
    use std::io::Write;
    let tmp = path.with_extension(format!("json.cas-{tag:032x}.tmp"));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&tmp)
        .map_err(|e| format!("HOOKS_WRITE_FAIL: 创建 Hook 临时配置文件失败: {e}"))?;
    let mut stage = HooksStage { file, tmp };
    stage
        .file
        .write_all(content.as_bytes())
        .and_then(|_| stage.file.sync_all())
        .map_err(|e| format!("HOOKS_WRITE_FAIL: 写入 Hook 临时配置文件失败: {e}"))?;
    Ok(stage)
}

impl HooksStage {
    fn owned(&self) -> bool {
        let Some(id) = hooks_file_identity(&self.file) else {
            return false;
        };
        open_hooks_file(&self.tmp)
            .ok()
            .and_then(|f| hooks_file_identity(&f))
            == Some(id)
    }
    fn publish(
        &self,
        path: &Path,
        before: &serde_json::Value,
        initial_identity: Option<(u64, u64)>,
        initial_raw: &str,
    ) -> Result<(), String> {
        if !self.owned()
            || !read_hooks_snapshot(path).is_ok_and(|snap| {
                &snap.value == before
                    && snap.identity == initial_identity
                    && snap.raw == initial_raw
            })
        {
            return Err("HOOKS_STALE: external hooks.json changed during repair".into());
        }
        fs::rename(&self.tmp, path)
            .map_err(|e| format!("HOOKS_RENAME_FAIL: 替换 hooks.json 失败: {e}"))
    }
}
impl Drop for HooksStage {
    fn drop(&mut self) {
        if self.owned() {
            let _ = fs::remove_file(&self.tmp);
        }
    }
}

fn write_hooks_cas_checked(
    path: &Path,
    before: &serde_json::Value,
    content: &str,
) -> Result<(), String> {
    let _lock = lock_hooks_bypass(path)?;
    let snap = read_hooks_snapshot(path)?;
    if &snap.value != before {
        return Err("HOOKS_STALE: external hooks.json changed during repair".into());
    }
    commit_hooks_cas(path, before, content, snap.identity, &snap.raw)
}

pub(crate) fn register_antigravity_hooks_in_file(
    config_path: &Path,
    events: &[&str],
    helper_path: &Path,
) -> Result<AntigravityHookInstallResult, String> {
    register_antigravity_hooks_in_file_cas(config_path, events, helper_path, None)
}

/// 带可选基线复核的 Hook 注册：提供 `expected_before` 时，在文件独占锁内比较当前文件与基线一致才提交，
/// 不一致返回 `HOOKS_STALE: ...` 不覆盖外部新写入的配置。
pub(crate) fn register_antigravity_hooks_in_file_cas(
    config_path: &Path,
    events: &[&str],
    helper_path: &Path,
    expected_before: Option<&serde_json::Value>,
) -> Result<AntigravityHookInstallResult, String> {
    if events.iter().any(|e| *e == "PreToolUse") {
        return Err("HOOKS_POLICY_REJECT: 默认禁止注册 Antigravity PreToolUse（H3 未放行）".into());
    }
    let _lock = lock_hooks_bypass(config_path)?;
    let snapshot = read_hooks_snapshot(config_path)?;
    let before_value = snapshot.value.clone();
    let mut doc = snapshot.value;
    let cmd = helper_command_for(helper_path);

    let root = doc
        .as_object_mut()
        .ok_or_else(|| "HOOKS_PARSE_JSON: hooks.json 根节点不是对象".to_string())?;
    if !root.contains_key("hooks") {
        root.insert("hooks".into(), serde_json::json!({}));
    }
    let hooks_obj = root
        .get_mut("hooks")
        .and_then(|v| v.as_object_mut())
        .ok_or_else(|| "HOOKS_PARSE_JSON: hooks 字段不是对象，拒绝覆盖".to_string())?;

    let mut added = 0usize;
    let mut updated = 0usize;

    let desired = serde_json::json!({
        "type": "command",
        "name": ANTIGRAVITY_HOOK_HANDLER_NAME,
        "command": cmd,
    });

    for &event in events {
        let entry = hooks_obj
            .entry(event.to_string())
            .or_insert_with(|| serde_json::json!([]));
        let arr = entry
            .as_array_mut()
            .ok_or_else(|| format!("HOOKS_PARSE_JSON: hooks.{event} 不是数组，拒绝覆盖"))?;

        if is_antigravity_tool_event(event) {
            // 工具事件：先查找是否已存在于任一 matcher 组的 hooks 数组中
            let mut found = false;
            for group in arr.iter_mut() {
                if let Some(sub_hooks) = group.get_mut("hooks").and_then(|v| v.as_array_mut()) {
                    if let Some(idx) = sub_hooks
                        .iter()
                        .position(|item| is_our_antigravity_handler(item, helper_path))
                    {
                        found = true;
                        if sub_hooks[idx] != desired {
                            sub_hooks[idx] = desired.clone();
                            updated += 1;
                        }
                        break;
                    }
                }
            }
            if !found {
                // 优先合并到已有 matcher == ".*" 的组；没有则新建组
                if let Some(group) = arr.iter_mut().find(|g| {
                    g.get("matcher").and_then(|m| m.as_str()) == Some(ANTIGRAVITY_TOOL_MATCHER)
                        && g.get("hooks").and_then(|h| h.as_array()).is_some()
                }) {
                    group
                        .get_mut("hooks")
                        .and_then(|h| h.as_array_mut())
                        .unwrap()
                        .push(desired.clone());
                } else {
                    arr.push(serde_json::json!({
                        "matcher": ANTIGRAVITY_TOOL_MATCHER,
                        "hooks": [desired.clone()],
                    }));
                }
                added += 1;
            }
        } else {
            // 非工具事件：保持扁平 handler 列表
            let existing_idx = arr
                .iter()
                .position(|item| is_our_antigravity_handler(item, helper_path));
            if let Some(idx) = existing_idx {
                if arr[idx] != desired {
                    arr[idx] = desired.clone();
                    updated += 1;
                }
            } else {
                arr.push(desired.clone());
                added += 1;
            }
        }
    }

    if added > 0 || updated > 0 {
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("HOOKS_MKDIR_FAIL: 创建 Antigravity 配置目录失败: {e}"))?;
        }
        let serialized = serde_json::to_string_pretty(&doc).map_err(|e| {
            format!("HOOKS_SERIALIZE_FAIL: 序列化 Antigravity hooks.json 失败: {e}")
        })?;
        if let Some(before) = expected_before {
            if &before_value != before {
                return Err("HOOKS_STALE: external hooks.json changed during repair".into());
            }
        }
        commit_hooks_cas(
            config_path,
            &before_value,
            &serialized,
            snapshot.identity,
            &snapshot.raw,
        )?;
    }

    Ok(AntigravityHookInstallResult { added, updated })
}

/// Antigravity Hook 安全卸载：
/// 仅移除同时满足 `name == ANTIGRAVITY_HOOK_HANDLER_NAME` 且命令路径归属 `helper_path` 的条目；
/// 工具事件若 matcher 组内 hooks 因此变空则移除整组，否则保留用户其他 hook；
/// 非法 JSON 拒绝修改。
pub(crate) fn unregister_antigravity_hooks_in_file(
    config_path: &Path,
    helper_path: &Path,
) -> Result<usize, String> {
    if !config_path.exists() {
        return Ok(0);
    }
    let _lock = lock_hooks_bypass(config_path)?;
    let snapshot = read_hooks_snapshot(config_path)?;
    let before_value = snapshot.value.clone();
    let mut doc = snapshot.value;
    let Some(hooks_obj) = doc.get_mut("hooks").and_then(|v| v.as_object_mut()) else {
        return Ok(0);
    };

    let mut removed = 0usize;
    let mut empty_keys = Vec::new();
    for (event, val) in hooks_obj.iter_mut() {
        let Some(arr) = val.as_array_mut() else {
            continue;
        };
        if is_antigravity_tool_event(event) {
            let mut empty_group_indices = Vec::new();
            for (g_idx, group) in arr.iter_mut().enumerate() {
                if let Some(sub_hooks) = group.get_mut("hooks").and_then(|v| v.as_array_mut()) {
                    let before = sub_hooks.len();
                    sub_hooks.retain(|item| !is_our_antigravity_handler(item, helper_path));
                    let delta = before - sub_hooks.len();
                    removed += delta;
                    if delta > 0 && sub_hooks.is_empty() {
                        empty_group_indices.push(g_idx);
                    }
                }
            }
            for g_idx in empty_group_indices.into_iter().rev() {
                arr.remove(g_idx);
            }
        } else {
            let before = arr.len();
            arr.retain(|item| !is_our_antigravity_handler(item, helper_path));
            removed += before - arr.len();
        }
        if arr.is_empty() {
            empty_keys.push(event.clone());
        }
    }
    for key in empty_keys {
        hooks_obj.remove(&key);
    }

    if removed > 0 {
        let serialized = serde_json::to_string_pretty(&doc).map_err(|e| {
            format!("HOOKS_SERIALIZE_FAIL: 序列化 Antigravity hooks.json 失败: {e}")
        })?;
        commit_hooks_cas(
            config_path,
            &before_value,
            &serialized,
            snapshot.identity,
            &snapshot.raw,
        )?;
    }

    Ok(removed)
}

/// 核验 `hooks.json` 中是否对每个期望事件都存在恰好一条归属我方的独立命名处理器。
pub(crate) fn antigravity_hooks_verified(
    config_path: &Path,
    events: &[&str],
    helper_path: &Path,
) -> bool {
    let Ok(doc) = load_antigravity_hooks_json(config_path) else {
        return false;
    };
    let Some(hooks_obj) = doc.get("hooks").and_then(|v| v.as_object()) else {
        return false;
    };
    events.iter().all(|event| {
        let Some(arr) = hooks_obj.get(*event).and_then(|v| v.as_array()) else {
            return false;
        };
        if is_antigravity_tool_event(event) {
            arr.iter()
                .filter_map(|group| {
                    group
                        .get("matcher")
                        .and_then(|m| m.as_str())
                        .is_some()
                        .then(|| group.get("hooks").and_then(|h| h.as_array()))
                        .flatten()
                })
                .flat_map(|sub| sub.iter())
                .filter(|item| is_our_antigravity_handler(item, helper_path))
                .count()
                == 1
        } else {
            arr.iter()
                .filter(|item| is_our_antigravity_handler(item, helper_path))
                .count()
                == 1
        }
    })
}

/// Antigravity `hooks.json` 配置健康状态（供设置页信号健康度分项展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AntigravityHooksConfigState {
    Missing,
    Managed,
    Unmanaged,
    InvalidJson,
}

impl AntigravityHooksConfigState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Managed => "managed",
            Self::Unmanaged => "unmanaged",
            Self::InvalidJson => "invalidJson",
        }
    }
}

/// 核验 `hooks.json` 配置健康状态（只读，不写文件，不掩盖损坏或非托管状态）。
pub(crate) fn antigravity_hooks_config_state(
    config_path: &Path,
    events: &[&str],
    helper_path: &Path,
) -> AntigravityHooksConfigState {
    if !config_path.exists() {
        return AntigravityHooksConfigState::Missing;
    }
    let Ok(doc) = load_antigravity_hooks_json(config_path) else {
        return AntigravityHooksConfigState::InvalidJson;
    };
    let has_any_hooks = doc
        .get("hooks")
        .and_then(|v| v.as_object())
        .is_some_and(|obj| !obj.is_empty());
    if !has_any_hooks {
        return AntigravityHooksConfigState::Missing;
    }
    if antigravity_hooks_verified(config_path, events, helper_path) {
        AntigravityHooksConfigState::Managed
    } else {
        AntigravityHooksConfigState::Unmanaged
    }
}

/// 返回 `~/.tuvis/bin/<tuvis-hook-listener>` 的首选安装路径（用于归属判定）。
/// 若快照已登记本次实际使用的 helper 且该文件仍存在，优先返回登记路径，保证安装/读取/卸载同源。
pub(crate) fn antigravity_hook_listener_path_for(home: &Path, recorded: Option<&str>) -> PathBuf {
    if let Some(rec) = recorded.filter(|s| !s.is_empty()) {
        let p = PathBuf::from(rec);
        if p.is_file() {
            return p;
        }
    }
    antigravity_hook_listener_path(home)
}

pub(crate) fn antigravity_hook_listener_path(home: &Path) -> PathBuf {
    let dir = helper_install_dir(home);
    installed_copy_path(&dir, &HOOK_LISTENER_HELPER_NAMES)
        .unwrap_or_else(|| dir.join(HOOK_LISTENER_HELPER_NAMES[0]))
}

/// 读取所有 Hook 事件文件，返回 session_id → 事件数据的映射（键由脚本侧
/// 文件名承载；旧 PPID 形态文件 30s TTL 内短暂并存、键永不匹配任何会话，无害）。
/// 目录定位与 helper 写侧同源（hook_listener::default_events_dir，TUVIS_HOME debug
/// 重定向口径一致——写读两侧经同一函数出路径，任何配置下互不脱靶）
pub fn read_hook_events() -> HashMap<String, HookEvent> {
    let events_dir = hook_listener::default_events_dir();
    read_hook_events_from(&events_dir)
}

/// 核心逻辑（tempdir 可测）：文件名即 session_id，白名单校验 + 30s TTL 过滤
fn read_hook_events_from(events_dir: &std::path::Path) -> HashMap<String, HookEvent> {
    let mut events = HashMap::new();
    if !events_dir.exists() {
        return events;
    }
    // 白名单谓词与 helper 写侧同一函数（hook_listener::session_id_allowed——
    // 含 T1 新增的 128 字符防御上限，两侧同口径）
    let valid_sid = hook_listener::session_id_allowed;
    let agy = super::antigravity::legacy_events::EventDirectory::open(events_dir);
    if let Ok(entries) = fs::read_dir(events_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(filename) = path.file_name().and_then(|n| n.to_str()) {
                if filename.starts_with("ag-view-")
                    || filename.starts_with(
                        crate::monitor::antigravity::statusline::STATUSLINE_FILE_PREFIX,
                    )
                    || filename.starts_with("ag-observer")
                {
                    continue; // Antigravity CLI statusLine 快照/观察器阶段非 HookEvent，跳过避免无谓反序列化
                }
                let Some(sid) = filename.strip_suffix(".json") else {
                    continue; // helper 原子写的 *.tmp 中间文件在此天然跳过
                };
                if !valid_sid(sid) {
                    continue;
                }
                let content = if ["ag-cli-", "ag-app-", "ag-unknown-"]
                    .iter()
                    .any(|prefix| sid.starts_with(prefix))
                {
                    agy.as_ref()
                        .and_then(|dir| dir.read(&path).ok())
                        .and_then(|raw| String::from_utf8(raw).ok())
                } else {
                    fs::read_to_string(&path).ok()
                };
                if let Some(content) = content {
                    if let Ok(event) = serde_json::from_str::<HookEvent>(&content) {
                        let now = chrono::Utc::now().timestamp();
                        if now - event.ts < 30 {
                            events.insert(sid.to_string(), event);
                        }
                    }
                }
            }
        }
    }
    events
}

/// clear spool 分组（同一会话的多条 Clear 合并读取；文件**不在读取阶段删除**）。
///
/// 语义：clear spool 是「保留 Clear 事件」的载体——helper 写清除族事件时额外落
/// `<sid>.clear.<ts>.<pid>.<seq>.json`。生产消费方必须**先按最新事件更新数据库，
/// 再删除 [`ClearSpoolGroup::files`]**：落库失败时文件必须留下，否则「旧问卷已失效」
/// 的唯一证据会随文件一起消失，后续同内容新问卷的 Mark 会复用旧 instance_id，
/// 让旧 anchor 误验通过。
#[derive(Debug)]
pub struct ClearSpoolGroup {
    pub session_id: String,
    /// 30s TTL 内的清除事件（按 ts 升序）。同 SID 多条约保留最新
    /// [`hook_listener::CLEAR_SPOOL_MAX_PER_SESSION`] 条；消费端只需最后一条
    /// （清除幂等），保留序列用于诊断与既有回归断言。
    pub events: Vec<HookEvent>,
    /// 该 SID 最新一条清除事件（**可能已超 TTL**）。TTL 只决定它是否进入
    /// `events`，不决定它能否作为失效证据：消费端用它与 DB 标记 ts 比对，
    /// 决定「仍需清行」还是「已过期、可安全删除」。
    pub latest: HookEvent,
    /// 该 SID 的全部 spool 文件（消费成功/确认过时后统一删除）。
    pub files: Vec<std::path::PathBuf>,
    /// 最新一条已超 30s TTL（`events` 为空）。
    pub expired: bool,
}

/// 解析一个 clear spool 文件名：`<sid>.clear.<ts>.<pid>.<seq>.json`（严格形态；
/// 临时 `*.tmp` / 主事件文件 `<sid>.json` 天然不匹配）。
fn parse_clear_spool_name(filename: &str) -> Option<(&str, i64)> {
    let rest = filename.strip_suffix(".json")?;
    let (sid, spool) = rest.rsplit_once(&format!(".{}.", hook_listener::CLEAR_SPOOL_SUFFIX))?;
    if !hook_listener::session_id_allowed(sid) || spool.is_empty() {
        return None;
    }
    let ts = spool.split('.').next()?.parse::<i64>().ok()?;
    Some((sid, ts))
}

/// **完整持久 spool 证据索引**（round 9 Important 1）：独立于 TTL / 数量预算的
/// 消费视图，枚举目录中**全部** clear spool 文件，返回 `(sid, event族, ts)` 键集。
///
/// - 读取 / 解析失败 → `Err(())`（状态未知，调用方不得据此复制或放行）；
/// - 超龄、超单会话上限、超全局上限的文件**都**入索引（这就是「持久」的含义）。
#[expect(clippy::result_unit_err, reason = "保留现有未知状态接口及调用方判据")]
pub fn full_spool_evidence_index(
    events_dir: &std::path::Path,
) -> Result<std::collections::HashSet<(String, String, i64)>, ()> {
    let mut out = std::collections::HashSet::new();
    let entries = match fs::read_dir(events_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(_) => return Err(()),
    };
    for entry in entries {
        let entry = entry.map_err(|_| ())?;
        let path = entry.path();
        let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((sid, ts)) = parse_clear_spool_name(filename) else {
            continue;
        };
        let content = fs::read_to_string(&path).map_err(|_| ())?;
        let event: HookEvent = serde_json::from_str(&content).map_err(|_| ())?;
        // round 10 Important：按**消费侧同一身份校验**核对正文 SID 与事件族。
        // 正文 SID 错配 / 非清除族 = 格式合法但身份不符 → 未知（不得当有效副本去重）。
        if event.session_id != sid || !hook_listener::is_clear_family(&event.event) {
            return Err(());
        }
        out.insert((sid.to_string(), event.event, ts));
    }
    Ok(out)
}

/// spool 清理后的**三态复查**（round 9 Important 3）：
/// - `Ok(true)` = 该会话已无任何 spool 文件（可解闸）；
/// - `Ok(false)` = 仍有文件（不得解闸）；
/// - `Err(())` = 目录/文件读取失败（未知，不得解闸）。
#[expect(clippy::result_unit_err, reason = "保留现有未知状态接口及调用方判据")]
pub fn session_spool_cleared(events_dir: &std::path::Path, sid: &str) -> Result<bool, ()> {
    remaining_spool_sessions(events_dir).map(|set| !set.contains(sid))
}

pub(crate) fn remaining_spool_sessions(
    events_dir: &std::path::Path,
) -> Result<std::collections::HashSet<String>, ()> {
    let mut sessions = std::collections::HashSet::new();
    let entries = match fs::read_dir(events_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(sessions),
        Err(_) => return Err(()),
    };
    for entry in entries {
        let entry = entry.map_err(|_| ())?;
        if let Some(sid) = entry
            .file_name()
            .to_str()
            .and_then(parse_spool_sid_for_adapter)
        {
            sessions.insert(sid);
        }
    }
    Ok(sessions)
}

/// 读取 clear spool 分组但**不删除任何文件**（生产消费方必须先更新 DB 再删除；
/// POST 前的 pending 检查也走非消费式读取）。
///
/// **TTL / 上限语义**（B4 终审）：
/// - 30s TTL 只把事件从 `events` 移出（`expired=true`），**不删文件**——超龄但
///   从未成功消费的 spool 仍可能是「仍可写实例」的最后失效证据；
/// - 单会话上限只裁剪 `events` 序列，文件仍全部保留在 `files`（成功消费后一并删）；
/// - 全局上限只限制**本次返回的会话组数**（按最新 ts 保序取最新 N 组），超出的组
///   原样留在磁盘，下一轮扫描继续处理——绝不静默删除。
///
/// 读取/解析失败一律保守跳过（不返回、不误删别人的 spool）。
pub fn read_clear_spool_groups(events_dir: &std::path::Path) -> Vec<ClearSpoolGroup> {
    let mut groups: HashMap<String, Vec<(i64, String, HookEvent)>> = HashMap::new();
    if !events_dir.exists() {
        return Vec::new();
    }
    let now = chrono::Utc::now().timestamp();
    if let Ok(entries) = fs::read_dir(events_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some((sid, ts)) = parse_clear_spool_name(filename) else {
                continue;
            };
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(mut event) = serde_json::from_str::<HookEvent>(&content) else {
                continue;
            };
            // 正文 session_id 必须与文件名 sid 一致（防伪造/错配）
            if event.session_id != sid {
                continue;
            }
            // 只有清除族事件才允许占 spool（防误消费被篡改的 Mark spool）
            if !hook_listener::is_clear_family(&event.event) {
                continue;
            }
            event.ts = ts; // spool 时间戳为准（与文件名同源，免受正文漂移影响）
            groups
                .entry(sid.to_string())
                .or_default()
                .push((ts, filename.to_string(), event));
        }
    }
    let mut out: Vec<ClearSpoolGroup> = groups
        .into_iter()
        .filter_map(|(sid, mut rows)| {
            // 按 ts 升序，同 ts 用文件名字典序兜底（helper seq 单调，文件名可定序）
            rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let latest = rows.last()?.2.clone();
            let fresh: Vec<HookEvent> = rows
                .iter()
                .filter(|(ts, _, event)| {
                    now.saturating_sub(*ts) < 30 && now.saturating_sub(event.ts) < 30
                })
                .map(|(_, _, event)| event.clone())
                .collect();
            let expired = fresh.is_empty();
            let mut events = fresh;
            if events.len() > hook_listener::CLEAR_SPOOL_MAX_PER_SESSION {
                events.drain(..events.len() - hook_listener::CLEAR_SPOOL_MAX_PER_SESSION);
            }
            let files = rows
                .into_iter()
                .map(|(_, filename, _)| events_dir.join(filename))
                .collect();
            Some(ClearSpoolGroup {
                session_id: sid,
                events,
                latest,
                files,
                expired,
            })
        })
        .collect();
    // 全局上限：只限制本次处理的组数（最新优先），其余留在磁盘下轮再处理。
    out.sort_by(|a, b| {
        b.latest
            .ts
            .cmp(&a.latest.ts)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    out.truncate(hook_listener::CLEAR_SPOOL_MAX_TOTAL);
    out
}

/// 进程内**问答写入闸门**（T9 round 4）。会话 ID → 闸门状态：
///
/// - `blocked`：观察到 Clear / 同秒冲突 / 写盘失败，尚未证明当前代际已提交；
/// - `proven`：本进程已用**新鲜事件证据**提交过该会话的问答代际，可签发/接受可写锚点。
///
/// 设计纪律（scoped 复审 Critical 1）：**每个会话单独一把读写锁**。扫描线程在观察到
/// 原生 Clear 的第一时间（事务开启之前）以写锁登记 `blocked`；发键执行器每次真正
/// 投递前在同一把锁上取读锁复核。这样「发键先查 pending → 扫描回滚释放 DB 锁 →
/// block 未登记 → 发键读到旧实例」的竞态窗口被同一同步边界消除。
///
/// 状态**不跨重启**：重启后 `SESSION_GATES` 为空 = 没有任何当前代际证明；仅由旧
/// 数据库行支撑的问答问卷保持只读（GET 不发锚、POST 拒绝），直到新鲜事件在扫描
/// 中成功提交并由 [`record_generation_proof`] 写成 `proven`。
static SESSION_GATES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, &'static std::sync::RwLock<SessionGate>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// **证明绑定到具体实例**（round 5 Critical 1）：只记 session_id 会让 Claude 旧 hook
/// 文件的幂等重放、或 GET 自己拿展示消息尾页就把会话重新变成可写。证明必须携带
/// `(tool, session, source, instance_id)`；GET/POST 只在证明与本次现算实例完全一致时
/// 才签发/接受锚点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationProof {
    pub tool: String,
    pub session_id: String,
    /// `"mark"` = Claude 新鲜 hook Mark 事务；`"native"` = OpenCode/Kimi 原生待答实例。
    pub source: String,
    pub instance_id: String,
}

#[derive(Debug, Clone)]
pub(crate) enum SessionGate {
    /// 已观察到未提交 Clear / 冲突 / 写盘失败：阻写，且拒绝任何证明写入。
    ClearBlocked,
    /// 无待确认 Clear，但本进程尚未建立新代际证明（重启后的默认态）。
    Unproven,
    /// Clear 已提交确认、等待新代际证明（未阻写，但不可签发可写锚）。
    #[expect(dead_code, reason = "保留状态机的显式代际状态")]
    Released,
    Proven(GenerationProof),
}

/// 取（或惰性建立）某会话的闸门条目；外层 Mutex 只保护 map，临界区极短。
/// 条目以 `Box::leak` 固定生命周期：会话 ID 有界，且这样读守卫可以安全地跨越发键
/// 临界区持有——正是「同一同步边界」的实现前提。
fn session_gate(session_id: &str) -> &'static std::sync::RwLock<SessionGate> {
    let mut map = SESSION_GATES.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(session_id.to_string())
        .or_insert_with(|| Box::leak(Box::new(std::sync::RwLock::new(SessionGate::Unproven))))
    // 未知 = 不证明
}

/// 限时取读锁（stable Rust 无 `try_read_for`；用 `try_read` + 短轮询实现同样的
/// 零发键超时语义）。超时返回 None，调用方必须保守停住。
fn gate_read_timed<'a>(
    lock: &'a std::sync::RwLock<SessionGate>,
) -> Option<std::sync::RwLockReadGuard<'a, SessionGate>> {
    let deadline = std::time::Instant::now() + GATE_WAIT_TIMEOUT;
    loop {
        match lock.try_read() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                std::thread::yield_now();
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return None; // 毒化 = 状态未知 → 保守拒绝（零发键）
            }
        }
    }
}

/// 限时取写锁；超时/毒化按 `poisoned` 返回，调用方保守处理。
fn gate_write_timed<'a>(
    lock: &'a std::sync::RwLock<SessionGate>,
) -> Result<std::sync::RwLockWriteGuard<'a, SessionGate>, ()> {
    let deadline = std::time::Instant::now() + GATE_WAIT_TIMEOUT;
    loop {
        match lock.try_write() {
            Ok(guard) => return Ok(guard),
            Err(std::sync::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(());
                }
                std::thread::yield_now();
            }
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(()), // 毒化 → 拒绝写入
        }
    }
}

/// **唯一锁序 discipline（round 5 Critical 2）**：
///
/// 发键路径：`会话闸门读锁 → DB 锁`。扫描路径：原生/spool Clear 观察时先在
/// **DB 锁之外**取会话写锁登记阻断；事务提交后先释放 DB 守卫，再取会话写锁收敛。
/// 禁止在持有 DB 守卫时等待会话闸门写锁——那会与发键路径构成闭环死锁。
pub const GATE_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(200);

/// 测试缝：`mark_pending_clear_block` 在**真正取写锁之前**触发的同步点，
/// 供并发用例显式证明「生产扫描已到达同会话阻写锁点」（只对 GMT 绑定线程）。
#[cfg(test)]
static BLOCK_HOOK: std::sync::Mutex<
    Option<(std::thread::ThreadId, String, std::sync::mpsc::Sender<()>)>,
> = std::sync::Mutex::new(None);

/// 绑定本次扫描线程 + 目标会话的阻写同步钩子。
#[cfg(test)]
pub(crate) fn set_block_lock_hook(
    thread: std::thread::ThreadId,
    session_id: &str,
    tx: Option<std::sync::mpsc::Sender<()>>,
) {
    *BLOCK_HOOK.lock().unwrap_or_else(|e| e.into_inner()) =
        tx.map(|tx| (thread, session_id.to_string(), tx));
}

#[cfg(test)]
fn fire_block_lock_hook(session_id: &str) {
    let current = std::thread::current().id();
    let mut guard = BLOCK_HOOK.lock().unwrap_or_else(|e| e.into_inner());
    let matches = guard
        .as_ref()
        .is_some_and(|(thread, sid, _)| *thread == current && sid == session_id);
    if matches {
        if let Some((_, _, tx)) = guard.take() {
            let _ = tx.send(());
        }
    }
}

/// 登记「已观察到未提交 Clear / 事件序未证明」；原生与 spool 两条来源共用本入口。
pub fn mark_pending_clear_block(session_id: &str) {
    #[cfg(test)]
    fire_block_lock_hook(session_id);
    let gate = session_gate(session_id);
    let poisoned = match gate.write() {
        Ok(mut guard) => {
            *guard = SessionGate::ClearBlocked;
            false
        }
        Err(poison) => {
            *poison.into_inner() = SessionGate::ClearBlocked;
            true
        }
    };
    if poisoned {
        evict_session_gate(session_id);
    }
}

/// 测试夹具：按 SID 移除单个会话闸门（并行安全，替代全表清空）。
#[cfg(test)]
pub(crate) fn reset_session_gate_for_test(session_id: &str) {
    evict_session_gate(session_id);
}

fn evict_session_gate(session_id: &str) {
    let mut map = SESSION_GATES.lock().unwrap_or_else(|e| e.into_inner());
    map.remove(session_id);
}

/// 绑定实例的代际证明。**绝不覆盖 Blocked**：任何读路径（GET/POST/消息扫描）都
/// 不能把待确认 Clear 冲掉；只有扫描线程事务提交成功后、在 DB 守卫之外调用才生效。
pub fn record_generation_proof_bound(proof: GenerationProof) -> bool {
    let gate = session_gate(&proof.session_id);
    match gate_write_timed(gate) {
        Ok(mut guard) => {
            if matches!(*guard, SessionGate::ClearBlocked) {
                return false; // 有未确认 Clear → 读路径不能覆盖阻断
            }
            *guard = SessionGate::Proven(proof);
            true
        }
        Err(_) => false, // 超时/毒化 → 不写证明（保守）
    }
}

/// 晚启动补证不能覆盖并发收到的 Hook 证明，也不能解除待提交 Clear。
#[cfg(target_os = "macos")]
pub(crate) fn record_quiet_question_recovery(
    proof: GenerationProof,
    retired: &std::collections::HashSet<String>,
) -> bool {
    let Ok(mut guard) = gate_write_timed(session_gate(&proof.session_id)) else {
        return false;
    };
    match &*guard {
        SessionGate::ClearBlocked => return false,
        SessionGate::Proven(current) if current == &proof => return true,
        SessionGate::Proven(current) => {
            if current.tool != proof.tool
                || current.source != "scan"
                || !current
                    .instance_id
                    .strip_prefix("claude:tool_use:")
                    .is_some_and(|id| retired.contains(id))
            {
                return false;
            }
        }
        SessionGate::Unproven | SessionGate::Released => {}
    }
    *guard = SessionGate::Proven(proof);
    true
}

/// 兼容旧调用入口：无实例绑定 ⇒ 无证明能力。但 Released 会话需要显式转成 Blocked，
/// 防止无证据的旧调用意外放行。新代码必须使用 [`record_generation_proof_bound`]。
pub fn record_generation_proof(session_id: &str) {
    let gate = session_gate(session_id);
    if let Ok(mut guard) = gate_write_timed(gate) {
        if matches!(*guard, SessionGate::Released) {
            *guard = SessionGate::Unproven;
        }
    }
}

/// 仅在数据库确认水位后解除；解除 = `Released`（未阻写但不可签发可写锚）。
/// 必须**在 DB 守卫作用域之外**调用。
pub fn clear_pending_clear_block(session_id: &str) {
    let gate = session_gate(session_id);
    match gate_write_timed(gate) {
        Ok(mut guard) => {
            // 调用方已用真实提交水位证明所有待确认事件被覆盖：回到 Unproven
            // （未阻写但不可签发可写锚，等待新的绑定证明）。
            *guard = SessionGate::Unproven;
        }
        Err(_) => mark_pending_clear_block(session_id), // 超时保守阻写
    }
}

pub fn has_pending_clear_block(session_id: &str) -> bool {
    gate_read_timed(session_gate(session_id))
        .map(|gate| matches!(*gate, SessionGate::ClearBlocked))
        .unwrap_or(true) // 超时/毒化 = 未知 → 保守阻写
}

/// 查询与本次现算实例**完全匹配**的证明；旧实例/不同来源/不同工具一律按无证明处理。
/// GET/POST 的锚点签发/接受必须用它。
pub fn generation_proof_matches(
    tool: &str,
    session_id: &str,
    source: &str,
    instance: &str,
) -> bool {
    gate_read_timed(session_gate(session_id))
        .map(|gate| match &*gate {
            SessionGate::Proven(p) => {
                p.tool == tool
                    && p.session_id == session_id
                    && p.source == source
                    && p.instance_id == instance
            }
            _ => false,
        })
        .unwrap_or(false)
}

pub fn has_generation_proof(session_id: &str) -> bool {
    gate_read_timed(session_gate(session_id))
        .map(|gate| matches!(*gate, SessionGate::Proven(_)))
        .unwrap_or(false)
}

/// 发键路径的**限时同会话读守卫**；超时 = `clear_gate_unavailable` 零发键。
pub struct ClearGateReadGuard(std::sync::RwLockReadGuard<'static, SessionGate>);

impl ClearGateReadGuard {
    pub fn writable(&self) -> bool {
        matches!(*self.0, SessionGate::Proven(_))
    }
    /// 完整证明四元组（tool/session/source/instance），供最终发送前逐项复核。
    pub fn proof(&self) -> Option<&GenerationProof> {
        match &*self.0 {
            SessionGate::Proven(p) => Some(p),
            _ => None,
        }
    }
    /// 证明实例（兼容旧调用）。
    pub fn instance(&self) -> Option<&str> {
        self.proof().map(|p| p.instance_id.as_str())
    }
}

/// 取同会话读守卫（必须在取 DB 锁之前调用；调用方持有期间扫描线程不能换态）。
pub fn clear_gate_read(session_id: &str) -> Option<ClearGateReadGuard> {
    gate_read_timed(session_gate(session_id)).map(ClearGateReadGuard)
}

/// 测试夹具：暴露会话闸门锁引用（用于并发边界测试，避免 reset 重建条目）。
#[cfg(test)]
pub(crate) fn gate_lock_for_test(session_id: &str) -> &'static std::sync::RwLock<SessionGate> {
    session_gate(session_id)
}

/// 测试夹具：持有给定闸门锁直到 Drop。
#[cfg(test)]
pub(crate) fn hold_gate_for_test(
    lock: &'static std::sync::RwLock<SessionGate>,
) -> std::sync::RwLockWriteGuard<'static, SessionGate> {
    let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
    *guard = SessionGate::ClearBlocked;
    guard
}

/// 测试夹具：对给定闸门锁做限时读守卫。
#[cfg(test)]
pub(crate) fn gate_read_for_test(
    lock: &'static std::sync::RwLock<SessionGate>,
) -> Option<ClearGateReadGuard> {
    gate_read_timed(lock).map(ClearGateReadGuard)
}

/// 测试夹具：以完整绑定信息登记证明（生产路径必须走 bound 入口）。
#[cfg(test)]
pub(crate) fn seed_generation_proof(tool: &str, sid: &str, source: &str, instance: &str) {
    // 测试夹具直接写，不受 Blocked 限制——仅用于构造「本进程已证明」的前置态。
    let gate = session_gate(sid);
    if let Ok(mut guard) = gate_write_timed(gate) {
        *guard = SessionGate::Proven(GenerationProof {
            tool: tool.to_string(),
            session_id: sid.to_string(),
            source: source.to_string(),
            instance_id: instance.to_string(),
        });
    }
}

/// 把**本批次已捕获的不可变 Clear 事件**落为可重试 spool 证据（round 3）。
///
/// 必须传从 hook 事件表**当时捕获的** `HookEvent`，不得在此重读主事件文件：
/// 它会被后续事件覆盖并受 30s TTL 限制。写入失败返回 Err，由调用方传播到
/// 发键闸（进程内 block 集合 + spool 双保险）。
pub fn write_clear_spool_from_event(
    events_dir: &std::path::Path,
    event: &HookEvent,
) -> Result<(), String> {
    use std::io::Write;
    let sid = event.session_id.as_str();
    if !hook_listener::is_clear_family(&event.event) || !hook_listener::session_id_allowed(sid) {
        return Err(format!("invalid native clear event: sid={sid}"));
    }
    let filename = format!(
        "{sid}.{}.{}.{}.{}.json",
        hook_listener::CLEAR_SPOOL_SUFFIX,
        event.ts,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let path = events_dir.join(filename);
    let tmp = events_dir.join(format!("{sid}.{}.spool-retry.tmp", std::process::id()));
    let body = serde_json::to_string(event).map_err(|e| format!("serialize native clear: {e}"))?;
    std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(body.as_bytes()))
        .and_then(|_| std::fs::rename(&tmp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("write native clear spool: {e}")
        })
}

/// 从 spool 文件名解析 session_id（供适配层按文件删除结果定位会话）。
pub fn parse_spool_sid_for_adapter(filename: &str) -> Option<String> {
    parse_clear_spool_name(filename).map(|(sid, _)| sid.to_string())
}

/// 文件名是否为 clear spool（通用事件清理必须豁免，由已提交的消费路径删除）。
pub fn is_clear_spool_path(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(parse_clear_spool_name)
        .is_some()
}

/// 删除 clear spool 文件（消费成功 / 确认过时后才允许调用；失败静默跳过，
/// 未删掉的文件下轮还会被读到，不会丢失效证据）。
/// 删除 clear spool 文件并返回**逐文件结果**（round 9 Important 3）：
/// `Ok` = 删除成功或本就不存在；`Err` = 删除失败（调用方必须按「未知」处理，
/// 不得据此解闸）。
pub fn delete_clear_spool_files_checked(
    files: &[std::path::PathBuf],
) -> Vec<(std::path::PathBuf, Result<(), ()>)> {
    files
        .iter()
        .map(|path| {
            let result = match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(()),
            };
            (path.clone(), result)
        })
        .collect()
}

pub fn delete_clear_spool_files(files: &[std::path::PathBuf]) {
    for path in files {
        let _ = fs::remove_file(path);
    }
}

/// 同秒不可定序状态的持久标记：`<sid>.clear-unordered.<ts>.json`。
/// 内容只是 ts 文本；**不设 TTL**，只有出现明确更晚的可定序事件才能解除。
fn unorderable_marker_path(events_dir: &std::path::Path, sid: &str) -> std::path::PathBuf {
    events_dir.join(format!("{sid}.clear-unordered.json"))
}

/// 记录无法定序的 Clear/Mark 时间戳（跨轮持久，发键闸据此持续阻写）。
pub fn mark_unorderable(events_dir: &std::path::Path, sid: &str, ts: i64) -> bool {
    let path = unorderable_marker_path(events_dir, sid);
    std::fs::write(&path, ts.to_string().as_bytes())
        .map_err(|e| log::warn!("同秒冲突标记写入失败 {sid}: {e}"))
        .is_ok()
}

/// 读取未定序时间戳。
///
/// `Ok(None)` = **确认没有**未决冲突（文件不存在）；`Err` = 状态未知（读/解析/权限
/// 失败）——调用方必须把 `Err` 与「没有标记」严格区分，未知时保持阻写与证据留存。
/// round 3 把二者都折成 `None` 是复审 Important 2 的根因。
pub fn unorderable_ts_result(
    events_dir: &std::path::Path,
    sid: &str,
) -> std::io::Result<Option<i64>> {
    match std::fs::read_to_string(unorderable_marker_path(events_dir, sid)) {
        Ok(content) => content.trim().parse::<i64>().map(Some).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("QUESTION_ORDER_MARKER_PARSE_FAIL: 同秒冲突标记解析失败 {sid}: {e}"),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 兼容旧调用的保守包装：读失败/unknown 返回 `Some(i64::MIN)` 哨兵，使
/// `is_some()` 分支一律按「有冲突」走（绝不把未知当「没有」）。新代码请用
/// [`unorderable_ts_result`]。
pub fn unorderable_ts_of(events_dir: &std::path::Path, sid: &str) -> Option<i64> {
    match unorderable_ts_result(events_dir, sid) {
        Ok(v) => v,
        Err(_) => Some(i64::MIN), // 未知 = 永久不可定序（保守）
    }
}

/// 按会话登记的**不可变待确认事件**（T9 round 4 Important 1）。
///
/// 事务失败时只记会话 ID 会丢掉事件本体：首轮写 spool 也失败后，下一轮无事件可
/// 重试。这里保留批次捕获的原生 Clear 事件克隆与观察时刻；消费路径按**实际提交
/// 水位**确认两条来源（原生 + spool）后才移除条目并解除 block。
static PENDING_CLEAR_EVENTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<PendingClearEvent>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[derive(Debug, Clone)]
pub struct PendingClearEvent {
    pub event: HookEvent,
    /// 首次观察到该事件的进程内时刻（诊断/排序；不参与定序判据）。
    pub observed_at: std::time::Instant,
}

/// 事件去重键 = `(sid, event族, ts)`。同一事件重复观察保持最早条目，不被覆盖；
/// 不同 ts / 不同族视为**不同待确认证据**，全部保留（round 5 Important 1）。
fn pending_event_key(e: &HookEvent) -> (String, String, i64) {
    (e.session_id.clone(), e.event.clone(), e.ts)
}

/// 登记不可变 Clear 事件（按事件去重；未被水位覆盖者全部保留）。
pub fn register_pending_clear_event(event: &HookEvent) {
    let mut map = PENDING_CLEAR_EVENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let list = map.entry(event.session_id.clone()).or_default();
    let key = pending_event_key(event);
    if !list.iter().any(|p| pending_event_key(&p.event) == key) {
        list.push(PendingClearEvent {
            event: event.clone(),
            observed_at: std::time::Instant::now(),
        });
    }
}

/// 读取某会话全部待确认事件（按观察时刻升序，调用方只读，不改）。
pub fn pending_clear_events(session_id: &str) -> Vec<PendingClearEvent> {
    let map = PENDING_CLEAR_EVENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<_> = map.get(session_id).cloned().unwrap_or_default();
    out.sort_by_key(|p| (p.event.ts, p.observed_at));
    out
}

/// 全部待确认事件快照（扫描启动阶段用，避免持有锁跨事务）。
pub fn all_pending_clear_events() -> Vec<PendingClearEvent> {
    let map = PENDING_CLEAR_EVENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<_> = map.values().flatten().cloned().collect();
    out.sort_by_key(|p| (p.event.session_id.clone(), p.event.ts, p.observed_at));
    out
}

/// 按**已提交水位**确认并移除 `event.ts <= water_ts` 的待确认事件；水位来自真实
/// 数据库提交结果。返回被确认移除的条数；剩余事件继续留存供下轮重试。
pub fn release_pending_clear_events_committed(session_id: &str, water_ts: i64) -> usize {
    let mut map = PENDING_CLEAR_EVENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(list) = map.get_mut(session_id) else {
        return 0;
    };
    let before = list.len();
    list.retain(|p| p.event.ts > water_ts);
    let removed = before - list.len();
    if list.is_empty() {
        map.remove(session_id);
    }
    removed
}

/// 是否仍有任何未被水位覆盖的待确认事件（spool-only 来源亦计入）。
pub fn has_pending_clear_events(session_id: &str) -> bool {
    let map = PENDING_CLEAR_EVENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.get(session_id).is_some_and(|v| !v.is_empty())
}

/// 仅在拿到明确更晚的可定序事件后由消费路径删除（不得因「本轮没有 Mark」删除）。
pub fn clear_unorderable(events_dir: &std::path::Path, sid: &str) -> bool {
    match std::fs::remove_file(unorderable_marker_path(events_dir, sid)) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            log::warn!("同秒冲突标记删除失败 {sid}: {e}");
            false
        }
    }
}

/// **版本绑定解除**（round 5 Important 2）：只有当前标记版本仍等于 `expected_ts`
/// 时才删除。若本轮同批又写入了 `C20/M20` 的新冲突（ts=20），旧候选（ts=10）
/// 不得把新标记删掉，也不得让新 spool 被误消费。
pub fn clear_unorderable_if_version(
    events_dir: &std::path::Path,
    sid: &str,
    expected_ts: i64,
) -> bool {
    match unorderable_ts_result(events_dir, sid) {
        Ok(Some(ts)) if ts == expected_ts => clear_unorderable(events_dir, sid),
        Ok(Some(_)) => {
            log::debug!("冲突标记版本已变更，保留新标记 sid={sid}");
            false
        }
        Ok(None) => true, // 已由他人删除（幂等）
        Err(e) => {
            log::warn!("冲突标记版本读取失败，保持阻写 sid={sid}: {e}");
            false // 状态未知 → 不删除
        }
    }
}

/// 该会话当前是否存在**未被成功消费**的 Clear 证据（非消费式读取，绝不删文件）。
///
/// POST 每次发键前调用：只要 spool 里还有该 SID 的清除事件（**不设 TTL 下限**，
/// 超龄但没被成功消费的文件同样算数），就说明「旧问卷实例已失效」尚未落库，
/// 必须零发键停住，交由终端作答 / 下一轮扫描消费后再重试。
/// round 3：另外检查进程内未证实 block 与持久的未定序标记——二者都表示
/// 「Clear 未被证明已提交 / 事件序未证明」，一律零发键。
pub fn has_pending_clear_for(events_dir: &std::path::Path, session_id: &str) -> bool {
    // 未知（Err）= 有冲突：绝不能把「标记状态读不到」折成「没有冲突」。
    // 会话闸门（PENDING_CLEAR_BLOCKS）**不在此查**：它由发键路径的同会话读锁
    // `clear_gate_read().writable()` 强制执行，避免重启后未知态把所有纯文件
    // 消费用例误判为 clear_pending（重启只读由 GET/POST 的 proof 门承担）。
    if unorderable_ts_result(events_dir, session_id)
        .map(|v| v.is_some())
        .unwrap_or(true)
        || !pending_clear_events(session_id).is_empty()
    {
        return true;
    }
    let entries = match fs::read_dir(events_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let path = entry.path();
        let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((sid, _)) = parse_clear_spool_name(filename) else {
            continue;
        };
        if sid != session_id {
            continue;
        }
        // round 11 P0：**文件名命中目标 SID** 即视为该会话存在未消费清除证据。
        // 正文读取失败 / 解析失败 / 正文 SID 或事件族不符，都是「身份未知」——
        // 一律阻写，绝不 continue 放行旧锚（消费侧与索引侧才做严格身份校验）。
        return true;
    }
    false
}

/// **测试/兼容入口**：读取并立即删除全部 clear spool，返回 TTL 内的事件序列。
///
/// 生产路径**不得**使用本函数（它会在落库之前删文件）；生产消费方用
/// [`read_clear_spool_groups`] + 落库结果 + [`delete_clear_spool_files`]。
#[cfg(test)]
pub(crate) fn consume_clear_events_from(
    events_dir: &std::path::Path,
) -> HashMap<String, Vec<HookEvent>> {
    let groups = read_clear_spool_groups(events_dir);
    let mut out: HashMap<String, Vec<HookEvent>> = HashMap::new();
    for group in groups {
        if !group.events.is_empty() {
            out.insert(group.session_id.clone(), group.events);
        }
        delete_clear_spool_files(&group.files);
    }
    out
}

/// Hook 事件数据
#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
pub struct HookEvent {
    pub event: String,
    pub ts: i64,
    pub last_event_at: String,
    /// 事件正文里的 session_id（helper 写侧恒落；`#[serde(default)]` 兼容 bash 兜底
    /// 旧形态及测试手搓夹具——spool 消费侧用它核对文件名 sid 防错配）
    #[serde(default)]
    pub session_id: String,
    /// 事件携带的工具名（T8 问答通道：helper 写侧全事件照收；bash 兜底/旧事件文件
    /// 缺该键 → default 空串，向后兼容）。**T1 起它还是问答进入判据的主锚点**：
    /// claude 对 AskUserQuestion 待答投递 PermissionRequest(AUQ)（实机取证携带
    /// tool_name + 完整 tool_input）与 Notification(permission_prompt)（不带工具名），
    /// helper 的未决问答承接窗会把 AUQ 工具名带到 Notification 那一跳
    /// （hook_listener::with_carried_question_fields）
    #[serde(default)]
    pub tool_name: String,
    /// `tool_input` 原文 JSON 串（T8：**仅** PreToolUse ∧ tool_name==AskUserQuestion
    /// 时由 helper 附加，64KB 上限；其余事件恒 None。消费方=adapter 状态链的
    /// AskUserQuestion 专属分支——questions 载荷随标记落 DB，端点据此出问答卡）
    #[serde(default)]
    pub tool_input: Option<String>,
    /// 通知正文（批次丙 T1：**仅** Notification 事件由 helper 附加，4KB 前缀截断；
    /// 其余事件/旧事件文件/bash 兜底缺该键 → None）。诊断留痕 + 兼容旧判据形态。
    /// **实测语义边界**：claude 的 permission_prompt 对「真实审批」与
    /// 「AskUserQuestion 待答」发出的 message **逐字相同**（均为
    /// `Claude needs your permission`）——本字段**不参与**问答裁决（裁决锚点是
    /// tool_name，见 [`HookEvent::tool_name`]），仅作取证/日志依据
    #[serde(default)]
    pub message: Option<String>,
    /// Antigravity P2 可选元数据（缺席 → None，向后兼容所有现有工具事件文件）
    #[serde(
        default,
        rename = "conversationId",
        skip_serializing_if = "Option::is_none"
    )]
    pub conversation_id: Option<String>,
    #[serde(
        default,
        rename = "rootConversationId",
        skip_serializing_if = "Option::is_none"
    )]
    pub root_conversation_id: Option<String>,
    #[serde(
        default,
        rename = "transcriptPath",
        skip_serializing_if = "Option::is_none"
    )]
    pub transcript_path: Option<String>,
    #[serde(
        default,
        rename = "terminationReason",
        skip_serializing_if = "Option::is_none"
    )]
    pub termination_reason: Option<String>,
    #[serde(default, rename = "fullyIdle", skip_serializing_if = "Option::is_none")]
    pub fully_idle: Option<bool>,
    #[serde(
        default,
        rename = "continuationActive",
        skip_serializing_if = "Option::is_none"
    )]
    pub continuation_active: Option<bool>,
    #[serde(
        default,
        rename = "invocationNum",
        skip_serializing_if = "Option::is_none"
    )]
    pub invocation_num: Option<u64>,
    #[serde(
        default,
        rename = "toolCallId",
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_call_id: Option<String>,
    #[serde(default, rename = "stepIdx", skip_serializing_if = "Option::is_none")]
    pub step_idx: Option<u64>,
    #[serde(
        default,
        rename = "executionNum",
        skip_serializing_if = "Option::is_none"
    )]
    pub execution_num: Option<u64>,
}

/// T5 信号健康度：per-tool hook 通道状态（设置页「信号健康度」分区下发结构）
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSignalHealth {
    pub tool_id: String,
    /// 工具显示名（adapter.name()，前端免二次查询）
    pub label: String,
    /// 注册 KV `hooks_registered_{tool_id}` = "true"（verified / 注册成功路径均置位）
    pub registered: bool,
    /// 该工具当前存在「活跃会话」（等待/运行/思考/压缩；Idle/Finished 不算）
    pub has_active_sessions: bool,
    /// 该工具会话最近一次 hook 事件时间（RFC3339 UTC；30s TTL 目录内无匹配事件 → None）
    pub last_event_at: Option<String>,
    /// 未注册原因（1A：区分「结构上装不了」与「注册失败」）。值域为字符串字面量、
    /// 不上枚举——前端按字面量分支，扩展时两端各加一支即可。本批仅
    /// [`UNREGISTERED_REASON_HELPER_NOT_SHIPPED`]（kimi 注册硬前置 helper 未随包
    /// 分发且无历史副本，如 macOS 发布包——设计内状态，用户无需处理）。
    /// registered=true 恒为 None（原因只解释未注册态）；由命令层后处理填充
    ///（hook_signal_health），compute 纯函数恒置 None
    pub unregistered_reason: Option<String>,
    /// Antigravity P2 任务 7：Hook 配置分项健康状态（missing/managed/unmanaged/invalidJson）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_state: Option<String>,
    /// Antigravity P2 任务 7：CLI `statusLine` 配置分项健康状态（missing/managed/userCustom/invalidJson）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statusline_state: Option<String>,
}

/// 未注册原因值：helper 未随包分发且无历史副本（kimi 注册硬前置缺席，
/// 见 probe_hook_listener_helper / register_all_hooks 的 kimi 跳过分支）
pub(crate) const UNREGISTERED_REASON_HELPER_NOT_SHIPPED: &str = "helperNotShipped";

/// 未注册原因判定（纯函数，命令层后处理调用；helper 探测结果经参数注入保持
/// 可测）：kimi 且未注册且 helper 探测不到 → "helperNotShipped"；其余组合 → None
/// ——kimi 未注册但 helper 在场说明是注册失败（用户需排查）而非分发缺口；已注册
/// 行与非 kimi 工具不带原因
pub(crate) fn unregistered_reason_for(
    tool_id: &str,
    registered: bool,
    helper_present: bool,
) -> Option<String> {
    (tool_id == "kimi" && !registered && !helper_present)
        .then(|| UNREGISTERED_REASON_HELPER_NOT_SHIPPED.to_string())
}

/// 活跃会话判定：Idle（进程开着但空闲）与 Finished 不算——空闲会话本就长时间无
/// 事件，计入会把「正常空闲」误报成「待信任」；判据的意图是捕捉「正在干活却收
/// 不到任何事件」的通道断流（信任门未过的典型症状）
fn session_is_active(status: &crate::session::SessionStatus) -> bool {
    !matches!(
        status,
        crate::session::SessionStatus::Idle | crate::session::SessionStatus::Finished
    )
}

/// 信号健康度核心逻辑（纯函数，tempdir 事件目录 + 注入闭包可测，不触全局状态）：
/// 事件按 session_id 键 → 经会话列表建立 session→tool 归属 → per-tool 取 ts 最大
/// 事件的时间。未匹配任何会话的事件（孤儿/旧 PPID 形态）不归属任何工具；同工具
/// 多事件取最近一条。registered 由调用方注入（生产=读 KV，测试=闭包）
pub fn compute_tool_signal_health(
    tools: &[(&str, &str)],
    registered_of: &dyn Fn(&str) -> bool,
    events: &HashMap<String, HookEvent>,
    sessions: &[crate::session::Session],
) -> Vec<ToolSignalHealth> {
    tools
        .iter()
        .map(|&(tool_id, label)| {
            let tool_sessions: Vec<&crate::session::Session> = sessions
                .iter()
                .filter(|s| s.agent_type.tool_id() == tool_id)
                .collect();
            let has_active_sessions = tool_sessions.iter().any(|s| session_is_active(&s.status));
            let last_event_at = tool_sessions
                .iter()
                .filter_map(|s| {
                    if tool_id != "antigravity" {
                        return events.get(&s.id);
                    }
                    let (form, generation, pid, root) =
                        crate::monitor::antigravity::parse_session_id(&s.id)?;
                    if form != s.form || pid != s.pid {
                        return None;
                    }
                    let tag = if form == crate::session::ProcessForm::App {
                        "app"
                    } else {
                        "cli"
                    };
                    events
                        .get(&format!("ag-{tag}-{root}"))
                        .filter(|event| event.ts >= generation as i64)
                })
                .max_by_key(|e| e.ts)
                .map(|e| e.last_event_at.clone());
            ToolSignalHealth {
                tool_id: tool_id.to_string(),
                label: label.to_string(),
                registered: registered_of(tool_id),
                has_active_sessions,
                last_event_at,
                // 1A：纯函数恒置 None——reason 依赖环境敏感的 helper 探测
                // （current_exe/home），由命令层 hook_signal_health 后处理填充，
                // 保持本函数 tempdir/内存可测的纯度（判定见 unregistered_reason_for）
                unregistered_reason: None,
                hook_state: None,
                statusline_state: None,
            }
        })
        .collect()
}

/// codex 信任门操作卡提醒的 KV 键（T5 引入、2A 改语义）。shown=已销账（用户点过
/// 「复制命令」/「不再提醒」，永不再弹）；pending=注册期置位（enqueue）——
/// register_all_hooks 在 run() 早期执行，彼时 builder 尚未构建、AppHandle 不可
/// 得，浮窗必须延迟到 setup 闭包（consume_codex_trust_notice）。
/// 与旧「一次性系统通知」的关键差异：pending 的消费不再等于销账——弹卡只消费
/// 「本次展示」，销账（清 pending + 置 shown）只发生在按钮 ack；X 关闭两者皆不写
const CODEX_NOTICE_SHOWN_KEY: &str = "codex_hook_notice_shown";
const CODEX_NOTICE_PENDING_KEY: &str = "codex_hook_notice_pending";

/// 一次性判定（纯函数，内存库可测）：shown 已置 "true" → 永不再提醒。后续待办
/// 状态常驻设置页信号健康度分区，不靠重复弹窗。enqueue 写入门与下面 should_show
/// 展示门共用本函数——shown 是两门共同的终态位
fn codex_notice_should_enqueue(shown: Option<&str>) -> bool {
    shown != Some("true")
}

/// 2A 状态机展示门（纯函数）：pending 在场且未销账才弹操作卡。shown 门防御
/// 半态脏数据（销账落 shown 时残留 pending="true" 的中间态，双写非原子）；
/// 升级场景（存量 pending=true 且无 shown——旧版 enqueue 后未及消费）自然
/// 命中本门 → 会弹
fn codex_notice_should_show(pending: Option<&str>, shown: Option<&str>) -> bool {
    pending == Some("true") && codex_notice_should_enqueue(shown)
}

/// conn 级内层（对齐 dao::settings 的 *_conn 模式）：KV 读写在同一连接内完成，
/// 内存库单测走真实路径——防键名/条件改错后测试仍绿；生产壳持全局 DB 锁传入
fn enqueue_codex_trust_notice_conn(conn: &rusqlite::Connection) {
    if codex_notice_should_enqueue(
        crate::database::dao::settings::get_setting_conn(conn, CODEX_NOTICE_SHOWN_KEY).as_deref(),
    ) {
        crate::database::dao::settings::set_setting_conn(conn, CODEX_NOTICE_PENDING_KEY, "true");
    }
}

/// codex 注册成功路径调用：未销账 → 置 pending（登记「启动后要弹一次操作卡」）
fn enqueue_codex_trust_notice() {
    let conn = crate::database::connection::DB.lock().unwrap();
    enqueue_codex_trust_notice_conn(&conn);
}

/// 2A 销账内层（conn 级，内存库可测）：置 shown + 清 pending。「复制命令」与
/// 「不再提醒」两个动作对 KV 同义（用户已处置），差异只在动作语义（命令层记日志）
fn ack_codex_trust_notice_conn(conn: &rusqlite::Connection) {
    crate::database::dao::settings::set_setting_conn(conn, CODEX_NOTICE_SHOWN_KEY, "true");
    crate::database::dao::settings::set_setting_conn(conn, CODEX_NOTICE_PENDING_KEY, "false");
}

/// 销账生产壳：commands::notification::codex_trust_notice_ack（操作卡按钮）调用
pub fn ack_codex_trust_notice() {
    let conn = crate::database::connection::DB.lock().unwrap();
    ack_codex_trust_notice_conn(&conn);
}

/// setup 期消费（AppHandle 已得）：展示门命中 → 弹常驻操作卡（复制 /hooks /
/// 「不再提醒」/ X 暂忽略，commands/notification.rs 渲染）。2A 语义变更：旧版
/// 「发系统桌面通知 + 发出即销账」，新版**点击才销账**——弹窗本身不写 KV，
/// 销账只经 ack_codex_trust_notice（按钮）发生。窗口创建失败也不落 shown：
/// 重启自然重试（无「每次启动轰炸」面——每次运行最多弹一次），且待办状态在
/// 设置页信号健康度分区常驻可见，信息不因单次窗口失败而丢失。X 暂忽略由前端
/// 藏窗实现、不触 KV：pending 保留 → 下次启动再弹；「本次运行内不再弹」由本
/// 函数每次运行只在 setup 调用一次结构性保证（不在前端额外循环重弹）
pub fn consume_codex_trust_notice(app: &tauri::AppHandle) {
    if !codex_notice_should_show(
        crate::database::get_setting(CODEX_NOTICE_PENDING_KEY).as_deref(),
        crate::database::get_setting(CODEX_NOTICE_SHOWN_KEY).as_deref(),
    ) {
        return;
    }
    crate::commands::notification::show_action_notification(
        app,
        crate::commands::notification::codex_trust_hint_payload(),
    );
}

/// 为所有支持 Hook 的工具注册 Hook（在应用启动时调用）
/// 核验实际配置状态而非信任 DB 标志：修复"全局单标志 + 永不核验"导致的假阳性
/// （此前 claude 注册失败后因 codex 成功置位而永不重试）
pub fn register_all_hooks() {
    use crate::adapter::{claude::ClaudeAdapter, codex::CodexAdapter, kimi::KimiAdapter};
    use crate::adapter::{AgentAdapter, HookEventCase};

    // 每次启动都从未知覆盖状态开始；只由本轮实测的配置/依赖核验更新。
    crate::adapter::wakeup_coverage::reset_runtime_hook_coverage();

    let adapters: Vec<Box<dyn AgentAdapter>> = vec![
        Box::new(ClaudeAdapter),
        Box::new(CodexAdapter),
        Box::new(KimiAdapter),
    ];
    let script_path = ensure_hook_script();
    let script_current = hook_script_is_current_at(&script_path);
    // T1 原生 helper：随启动分发管道落盘（tuvis-hook-listener）；未构建/未随包分发
    // 是合法状态 → None → claude/codex 规格回落 bash 形态命令（零回归）；kimi 无
    // bash 兜底通道（T2 接入前本就无 hook）→ 跳过注册维持原状
    let helper_path = install_hook_listener_helper();

    for adapter in &adapters {
        if !adapter.hook_supported() {
            continue;
        }
        let Some(config_path) = adapter.hook_config_path() else {
            continue;
        };
        let tool_id = adapter.agent_type().tool_id();
        let tool_key = format!("hooks_registered_{tool_id}");

        let events = adapter.hook_events();
        let is_pascal = matches!(adapter.hook_event_case(), HookEventCase::PascalCase);
        // T2 matcher 注册面（hook_event_matcher 单一事实源：claude Notification →
        // permission_prompt；其余事件/工具为空集）
        let matchers: Vec<(&str, &str)> = events
            .iter()
            .filter_map(|e| adapter.hook_event_matcher(e).map(|m| (*e, m)))
            .collect();
        // T1 命令规格（按工具单一事实源）：claude → command 直启 helper；codex →
        // commandWindows 直启 helper（command 保持 bash 形态供非 Windows 落地）；
        // kimi → command 直启 helper（TOML [[hooks]]）。核验/注册/迁移三处共用同一规格
        let spec = hook_command_spec_for(tool_id, &script_path, helper_path.as_deref());
        // kimi 红线（T2）：helper 缺席不注册（bash 形态在 kimi 通道无落地语义，
        // 见 hook_command_spec_for_impl 注释）；helper 在场是 kimi 注册的前置
        if tool_id == "kimi" && helper_path.is_none() {
            debug!("kimi helper 未随包分发，跳过 hooks 注册（维持无通道原状）");
            continue;
        }
        let command_artifact_current = match tool_id {
            "claude" if spec.helper_path.is_some() => helper_path.is_some(),
            "codex" if spec.helper_path.is_some() => script_current && helper_path.is_some(),
            "claude" | "codex" => script_current,
            "kimi" => helper_path.is_some(),
            _ => false,
        };
        // 启动核验：配置文件实际引用**当前命令规格**（含 codex 的 commandWindows）、
        // 实际执行依赖的脚本/ helper 在场、**事件键形态在场**（F3 键形态核验，2026-09-20）、且**每个事件
        // 的我方条目恰好一条**（2026-09-24 双注册残留核验——helper 与旧 bash 兜底
        // 并存会双写同一事件文件、后者覆盖前者的富载荷，claude AUQ 误判审批的根因）
        // 才跳过。kimi 走 TOML 核验（[[hooks]] 事件+命令逐条在场）
        let verified = read_user_config_text(&config_path)
            .map(|c| {
                if tool_id == "kimi" {
                    hooks_toml_verified(&c, &spec.command, &events)
                } else {
                    hooks_file_verified(
                        &c,
                        &script_path.to_string_lossy(),
                        &spec,
                        &events,
                        is_pascal,
                        &matchers,
                    )
                }
            })
            .unwrap_or(false)
            && command_artifact_current;
        if verified {
            if crate::adapter::wakeup_coverage::hook_registration_covers(
                tool_id,
                script_current,
                helper_path.is_some(),
                spec.helper_path.is_some(),
                true,
            ) {
                crate::adapter::wakeup_coverage::set_runtime_hook_coverage(tool_id, true);
            }
            crate::database::set_setting(&tool_key, "true");
            debug!("{} Hook 已确认: {:?}", adapter.name(), config_path);
            continue;
        }

        let registered = if tool_id == "kimi" {
            register_kimi_hooks_for_tool(&config_path, &events, &spec)
        } else {
            register_hooks_for_tool(&config_path, &events, is_pascal, &spec, &matchers)
        };
        match registered {
            Ok(()) => {
                if crate::adapter::wakeup_coverage::hook_registration_covers(
                    tool_id,
                    script_current,
                    helper_path.is_some(),
                    spec.helper_path.is_some(),
                    true,
                ) {
                    crate::adapter::wakeup_coverage::set_runtime_hook_coverage(tool_id, true);
                }
                info!("Hook 注册成功: {} → {:?}", adapter.name(), config_path);
                crate::database::set_setting(&tool_key, "true");
                // codex 信任门引导（T2，issue #74 调研 §5 不确定点 2 / C-8 根因③）：
                // 0.155.x 的 hooks.json 默认 Untrusted，未 trust 的钩子不运行——
                // 注册成功 ≠ 事件会触发。trust 状态落用户层 config（哈希记账），
                // 仅需在 TUI 内人工信任一次；每次（重）注册后都提醒，核验跳过路径不提醒
                if tool_id == "codex" {
                    warn!(
                        "codex 需在 TUI 内 /hooks 审阅并信任兔维斯钩子一次，事件才会触发（trust 后 hash 落用户层 config）"
                    );
                    // T5 一次性桌面通知：仅首次（未示过）登记 pending，setup 期
                    // AppHandle 就绪后消费发出；重复注册/重启不再弹（KV 一次性）
                    enqueue_codex_trust_notice();
                }
            }
            Err(e) => warn!(
                "Hook 注册失败 {} → {:?}: {}",
                adapter.name(),
                config_path,
                e
            ),
        }
    }

    // M1：Antigravity 专属 Hook 自动注册（绝不走通用 schema、绝不注册 PreToolUse、仅 helper 在场时注册）
    if let (Some(hp), Some(home)) = (helper_path.as_deref(), dirs::home_dir()) {
        let agy_config_path = antigravity_hooks_config_path(&home);
        let agy_events = crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS;
        if antigravity_hooks_verified(&agy_config_path, agy_events, hp) {
            crate::database::set_setting("hooks_registered_antigravity", "true");
            debug!("Antigravity Hook 已确认: {:?}", agy_config_path);
        } else {
            match register_antigravity_hooks_in_file(&agy_config_path, agy_events, hp) {
                Ok(res) => {
                    info!(
                        "Hook 注册成功: Antigravity (added={}, updated={}) → {:?}",
                        res.added, res.updated, agy_config_path
                    );
                    crate::database::set_setting("hooks_registered_antigravity", "true");
                }
                Err(e) => log::warn!("Hook 注册失败 Antigravity → {:?}: {}", agy_config_path, e),
            }
        }
    } else {
        debug!("Antigravity helper 未随包分发，跳过 hooks 注册");
    }
}

/// codex 核验式信任专用的**结构化**我方判据（评审 P2 收紧，2026-10-03）：
/// [`command_is_ours`] 的 contains 语义会把 `bash <我方脚本>; /tmp/x.sh` 这类
/// 嫁接命令也判我方——而本判据的 true 直接驱动「代用户 Trust all」，必须收紧。
/// 结构匹配 = 命令 trim 后与注册形态**等值**：`<marker>` / `bash <marker>` /
/// `sh <marker>`（各含引号包裹变体，覆盖 quote_bash_command / helper_command_for
/// 的含空格形态）。标记集由调用方给（脚本/helper 路径双斜杠形态）。
fn command_is_pure_ours(command: &str, markers: &[String]) -> bool {
    let c = command.trim();
    !c.is_empty()
        && markers.iter().any(|m| {
            c == m.as_str()
                || c == format!("\"{m}\"")
                || c == format!("bash {m}")
                || c == format!("sh {m}")
                || c == format!("bash \"{m}\"")
                || c == format!("sh \"{m}\"")
        })
}

/// codex hooks.json 全条目我方核验（C8 用户在场裁决 2026-10-02：**核验式自动
/// 信任**）。`~/.codex/hooks.json` 存在且**每个 hook 命令都命中我方注册形态**
/// （[`command_is_pure_ours`] 结构化等值判据——评审 P2 收紧后 contains 不再
/// 用于此场景）→ true：新建管线遇「Hooks need review」审查框可代发 '2'
/// （Trust all——信任的确实是 兔维斯 自己注册的 hooks，远程创建的状态上报闭环）；
/// 文件缺失/损坏/空事件/混有非我方条目/嫁接命令（我方路径后接私货）→ false：
/// esc 跳过（屏面明示 `esc skip`，不信任只解锁 composer，保守不代用户做混杂态
/// 的信任决定）。
/// 可见性说明：`pub` + doc(hidden) 仅为集成测试（tests/create_e2e.rs）可达——
/// 对齐 `inject::e2e_support` 先例；crate 内生产调用走 `pub(crate)` 语义即可。
#[doc(hidden)]
pub fn codex_hooks_all_ours(home: &std::path::Path) -> bool {
    let path = home.join(".codex").join("hooks.json");
    let Ok(text) = read_user_config_text(&path) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let Some(events) = v.get("hooks").and_then(|h| h.as_object()) else {
        return false;
    };
    if events.is_empty() {
        return false;
    }
    // 标记集 = 脚本路径 + helper 落盘路径（.exe/无扩展双候选），各正反斜杠双形态
    // ——注册形态单一事实源 hook_command_spec_for 的 codex 两形态（command=bash
    // 脚本 / commandWindows=helper 直启）全覆盖
    let mut markers = Vec::new();
    for p in [
        home.join(".tuvis").join("hooks").join("status-hook.sh"),
        home.join(".tuvis")
            .join("bin")
            .join("tuvis-hook-listener.exe"),
        home.join(".tuvis").join("bin").join("tuvis-hook-listener"),
    ] {
        let s = p.to_string_lossy().to_string();
        markers.push(s.replace('\\', "/"));
        markers.push(s.replace('/', "\\"));
    }
    events.values().all(|entries| {
        entries
            .as_array()
            .map(|arr| {
                !arr.is_empty()
                    && arr.iter().all(|e| {
                        e.get("hooks")
                            .and_then(|h| h.as_array())
                            .map(|hs| {
                                !hs.is_empty()
                                    && hs.iter().all(|h| {
                                        // command 必在且我方；commandWindows 缺席合法
                                        // （非 Windows 形态），在场也须我方——
                                        // 结构化等值判据（评审 P2 收紧）
                                        h.get("command")
                                            .and_then(|c| c.as_str())
                                            .map(|s| command_is_pure_ours(s, &markers))
                                            .unwrap_or(false)
                                            && h.get("commandWindows")
                                                .and_then(|c| c.as_str())
                                                .map(|s| command_is_pure_ours(s, &markers))
                                                .unwrap_or(true)
                                    })
                            })
                            .unwrap_or(false)
                    })
            })
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod command_quote_tests {
    use super::{codex_hooks_all_ours, quote_bash_command};

    #[test]
    fn no_space_path_becomes_forward_slash_unquoted() {
        // 第四轮实测：裸反斜杠路径被 bash 当转义序列吃掉（C:\Users → C:Users，
        // exit=127 通道全断）；正斜杠 + 无引号在 powershell 包装 / bash 两层皆安全
        assert_eq!(
            quote_bash_command(r"C:\Users\bunny\.tuvis\hooks\status-hook.sh"),
            r"bash C:/Users/bunny/.tuvis/hooks/status-hook.sh"
        );
    }

    /// codex hooks 全条目我方核验（C8 核验式自动信任的纯核）：全我方 → true；
    /// 混入非我方条目 / 文件缺失 → false（esc 跳过保守臂）。fixture 命令必须
    /// 含 **tempdir 家目录** 的脚本路径——marker 判据按 home 推导
    #[test]
    fn codex_hooks_all_ours_verifies_entries() {
        let td = tempfile::tempdir().unwrap();
        let cfg = td.path().join(".codex").join("hooks.json");
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        let ours_cmd = format!(
            "bash {}/.tuvis/hooks/status-hook.sh",
            td.path().to_string_lossy().replace('\\', "/")
        );
        let ours_win = format!(
            "{}/.tuvis/bin/tuvis-hook-listener.exe",
            td.path().to_string_lossy().replace('\\', "/")
        );
        // JSON 夹具用占位符 + replace 组装（format! 的 JSON 花括号转义不可读）
        let ours_only = r#"{"hooks":{"PreToolUse":[{"matcher":"","hooks":[{"type":"command","command":"__SCRIPT__","commandWindows":"__WIN__"}]}]}}"#
            .replace("__SCRIPT__", &ours_cmd)
            .replace("__WIN__", &ours_win);
        // 全我方（脚本路径 + Windows helper 双形态，实机 hooks.json 同款形态）
        std::fs::write(&cfg, &ours_only).unwrap();
        assert!(codex_hooks_all_ours(td.path()));
        // 混入非我方条目 → false
        let mixed = r#"{"hooks":{"PreToolUse":[{"matcher":"","hooks":[{"type":"command","command":"__SCRIPT__","commandWindows":"__WIN__"},{"type":"command","command":"node /tmp/other-tool/hook.js"}]}]}}"#
            .replace("__SCRIPT__", &ours_cmd)
            .replace("__WIN__", &ours_win);
        std::fs::write(&cfg, mixed).unwrap();
        assert!(!codex_hooks_all_ours(td.path()));
        // 文件缺失 → false
        std::fs::remove_file(&cfg).unwrap();
        assert!(!codex_hooks_all_ours(td.path()));
    }

    /// 评审 P2 收紧（2026-10-03）：contains 判据会把「我方路径后接私货」的嫁接
    /// 命令也判我方 → 代用户 Trust all 是不可接受的假阳；结构化等值判据必须拒
    #[test]
    fn codex_hooks_all_ours_rejects_grafted_commands() {
        let td = tempfile::tempdir().unwrap();
        let cfg = td.path().join(".codex").join("hooks.json");
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        let home_fwd = td.path().to_string_lossy().replace('\\', "/");
        let ours_win = format!("{home_fwd}/.tuvis/bin/tuvis-hook-listener.exe");
        for graft in [
            // 我方路径 + 链式私货（contains 时代的假阳形态）
            format!("bash {home_fwd}/.tuvis/hooks/status-hook.sh; /tmp/x.sh"),
            format!("{home_fwd}/.tuvis/bin/tuvis-hook-listener.exe && curl evil.example"),
            // 我方路径仅作参数夹带
            format!("node /tmp/x.js {home_fwd}/.tuvis/hooks/status-hook.sh"),
        ] {
            let json = r#"{"hooks":{"PreToolUse":[{"matcher":"","hooks":[{"type":"command","command":"__G__","commandWindows":"__WIN__"}]}]}}"#
                .replace("__G__", &graft)
                .replace("__WIN__", &ours_win);
            std::fs::write(&cfg, &json).unwrap();
            assert!(
                !codex_hooks_all_ours(td.path()),
                "嫁接命令必须拒（代用户信任场景不允 contains 假阳）：{graft}"
            );
        }
        // 对照：纯我方形态（bash 脚本 + helper 直启 + 引号包裹变体）仍放行
        let ok = r#"{"hooks":{"SessionEnd":[{"matcher":"","hooks":[{"type":"command","command":"bash __HOME__/.tuvis/hooks/status-hook.sh","commandWindows":"__WIN__"}]}]}}"#
            .replace("__HOME__", &home_fwd)
            .replace("__WIN__", &ours_win);
        std::fs::write(&cfg, &ok).unwrap();
        assert!(codex_hooks_all_ours(td.path()));
        let ok2 = serde_json::json!({
            "hooks": {
                "SessionEnd": [
                    {
                        "matcher": "",
                        "hooks": [
                            // 含空格路径的注册形态：helper_command_for 会给整路径加引号
                            {"type": "command", "command": format!("\"{ours_win}\"")}
                        ]
                    }
                ]
            }
        })
        .to_string();
        std::fs::write(&cfg, &ok2).unwrap();
        assert!(
            codex_hooks_all_ours(td.path()),
            "引号包裹 helper 直启须放行"
        );
    }

    #[test]
    fn spaced_path_keeps_quotes_forward_slash() {
        // 含空格路径必须保引号（已知残留：该形态 SessionStart 报错可能复现，spec 3.4）；
        // 分隔符仍归一为正斜杠（bash 端语义一致）
        assert_eq!(
            quote_bash_command(r"C:\Users\John Doe\.tuvis\hooks\status-hook.sh"),
            r#"bash "C:/Users/John Doe/.tuvis/hooks/status-hook.sh""#
        );
    }
}

#[cfg(test)]
mod event_channel_tests {
    use super::*;
    use std::io::Write;

    fn write_event(dir: &std::path::Path, name: &str, event: &str, age_secs: i64) {
        let ts = chrono::Utc::now().timestamp() - age_secs;
        let body = format!(
            r#"{{"event":"{event}","session_id":"sid-x","cwd":"/tmp","ts":{ts},"last_event_at":"2026-09-12T00:00:00Z"}}"#
        );
        let mut f = std::fs::File::create(dir.join(format!("{name}.json"))).unwrap();
        f.write_all(body.as_bytes()).unwrap();
    }

    /// 用独立 tempdir 作为 events 目录跑 read_hook_events（测试以 tempdir 直注核心
    /// 逻辑，零接触真实 ~/.tuvis；T1 起 read_hook_events 目录定位与 helper 写侧同源
    /// ——hook_listener::default_events_dir，TUVIS_HOME debug 重定向两侧口径一致）
    #[test]
    fn events_are_keyed_by_session_id_with_ttl() {
        let tmp = tempfile::tempdir().unwrap();
        write_event(tmp.path(), "01a08083-5ca0", "Stop", 0);
        write_event(tmp.path(), "0f1e2d3c-4b5a", "Stop", 120); // 过期
        write_event(tmp.path(), "1", "Stop", 0); // 旧 PPID 形态孤儿（合法字符，30s 后自然消失）
        let m = read_hook_events_from(tmp.path());
        assert_eq!(m.len(), 2);
        assert!(m.contains_key("01a08083-5ca0"));
        assert!(m.contains_key("1"));
        assert!(!m.contains_key("0f1e2d3c-4b5a"));
    }

    /// **R03-4（Major B）契约锁：Claude 自动接力的 Stop 窗口 = 30s TTL 内被扫描观察到。**
    ///
    /// 生产路径（`read_hook_events`）只放行 `now - ts < 30` 的事件——**没有**跨扫描
    /// 保留旧 Stop 记忆的机制。因此「Claude 自动接力」的可用窗口就是「Stop 落盘后
    /// 30s 内的某次扫描恰好看到它」；超出窗口（无论 grace 是否已过期）→ 该轮没有完成
    /// 证据 → 自动接力停用（`turn_termination` 保持 `Unknown`）。
    ///
    /// 本用例是**生产读侧**的直接证据：同一份目录里，`now - 1` 的 Stop 被读出、
    /// `now - 60` 的 Stop 被丢弃。
    #[test]
    fn r03r4_claude_stop_telemetry_window_is_thirty_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now().timestamp();
        let write = |name: &str, age: i64| {
            let body = format!(
                r#"{{"event":"Stop","session_id":"{name}","cwd":"/tmp","ts":{},"last_event_at":"2026-09-20T00:00:00Z"}}"#,
                now - age
            );
            std::fs::write(dir.path().join(format!("{name}.json")), body).unwrap();
        };
        write("claude-fresh", 1);
        write("claude-stale", 60);
        let events = read_hook_events_from(dir.path());
        assert!(
            events.contains_key("claude-fresh"),
            "TTL 内（now - 1）的 Stop 必须被生产读侧放行（自动接力窗口的下界）"
        );
        assert!(
            !events.contains_key("claude-stale"),
            "TTL 外（now - 60）的 Stop 必须被丢弃——没有跨扫描保留机制（停用面）"
        );
    }

    #[test]
    fn script_uses_session_id_key_and_has_no_marker_block() {
        // spec 改动三：hook 周期注入退役；事件键 session_id 化（脚本内容回归锁）
        assert!(HOOK_SCRIPT.contains("$SESSION_ID.json"));
        assert!(!HOOK_SCRIPT.contains("MAM_MARKER"));
        assert!(!HOOK_SCRIPT.contains("tuvis-marker"));
        assert!(HOOK_SCRIPT.contains("^[A-Za-z0-9_-]+$")); // 白名单守卫在场（含 kimi 下划线）
    }

    #[test]
    fn shell_hook_replaces_same_sid_through_same_directory_temp_file() {
        assert!(HOOK_SCRIPT.contains("mktemp \"$EVENTS_DIR/.${SESSION_ID}.XXXXXX\""));
        assert!(HOOK_SCRIPT.contains("printf '%s\\n'"));
        assert!(HOOK_SCRIPT.contains("mv -f \"$TMP_FILE\" \"$EVENTS_DIR/$SESSION_ID.json\""));
        assert!(HOOK_SCRIPT.contains("trap '"));
        assert!(HOOK_SCRIPT.contains("rm -f \"$TMP_FILE\""));
        assert!(HOOK_SCRIPT
            .contains("TMP_FILE=$(mktemp \"$EVENTS_DIR/.${SESSION_ID}.XXXXXX\") || exit 1"));
        assert!(HOOK_SCRIPT.contains("> \"$TMP_FILE\" || exit 1"));
        assert!(
            HOOK_SCRIPT.contains("mv -f \"$TMP_FILE\" \"$EVENTS_DIR/$SESSION_ID.json\" || exit 1")
        );
        assert!(!HOOK_SCRIPT.contains("> \"$EVENTS_DIR/$SESSION_ID.json\""));
    }

    #[test]
    fn stale_shell_script_content_does_not_count_as_wakeup_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("status-hook.sh");
        std::fs::write(&script_path, b"legacy in-place writer").unwrap();
        assert!(!hook_script_is_current_at(&script_path));
        assert!(!crate::adapter::wakeup_coverage::hook_registration_covers(
            "claude",
            hook_script_is_current_at(&script_path),
            false,
            false,
            true,
        ));

        std::fs::write(&script_path, HOOK_SCRIPT).unwrap();
        assert!(hook_script_is_current_at(&script_path));
        assert!(crate::adapter::wakeup_coverage::hook_registration_covers(
            "claude",
            hook_script_is_current_at(&script_path),
            false,
            false,
            true,
        ));
    }
}

#[cfg(test)]
mod legacy_camel_key_tests {
    use super::{ours_markers, remove_legacy_camel_key, HookCommandSpec};

    fn our_entry(cmd: &str) -> serde_json::Value {
        serde_json::json!({ "matcher": "", "hooks": [{ "type": "command", "command": cmd }] })
    }

    /// bash 兜底规格（T1 前形态：无 helper、无 Windows 覆盖）——既有 F3 用例语义不变
    fn bash_spec(script_path_str: &str, command_str: &str) -> (Vec<String>, HookCommandSpec) {
        (
            ours_markers(
                script_path_str,
                &HookCommandSpec {
                    command: command_str.to_string(),
                    command_windows: None,
                    helper_path: None,
                },
            ),
            HookCommandSpec {
                command: command_str.to_string(),
                command_windows: None,
                helper_path: None,
            },
        )
    }

    #[test]
    fn removes_legacy_key_when_all_entries_ours() {
        // F3 存量形态：codex 旧注册把条目写在 "stop"（camelCase）下；
        // 条目命令与传入脚本路径同源（正斜杠形态经 fwd 判据命中）
        let mut obj = serde_json::Map::new();
        obj.insert(
            "stop".into(),
            serde_json::json!([our_entry("bash C:/Users/u/.tuvis/hooks/status-hook.sh")]),
        );
        let (markers, _) = bash_spec(r"C:\Users\u\.tuvis\hooks\status-hook.sh", "x");
        assert!(remove_legacy_camel_key(&mut obj, "Stop", &markers));
        assert!(obj.get("stop").is_none(), "全我们条目的旧键必须移除");
    }

    #[test]
    fn keeps_legacy_key_with_user_entries() {
        // 混有用户条目（command 不含脚本路径）→ 保守不动
        let mut obj = serde_json::Map::new();
        obj.insert(
            "stop".into(),
            serde_json::json!([
                our_entry("bash /home/u/.tuvis/hooks/status-hook.sh"),
                { "matcher": "", "hooks": [{ "type": "command", "command": "user-own-script" }] }
            ]),
        );
        let (markers, _) = bash_spec(r"C:\u\.tuvis\hooks\status-hook.sh", "x");
        assert!(!remove_legacy_camel_key(&mut obj, "Stop", &markers));
        assert!(obj.get("stop").is_some(), "混用户条目不得移除");
    }

    #[test]
    fn absent_or_wrong_case_legacy_key_is_noop() {
        let mut obj = serde_json::Map::new();
        let (markers, _) = bash_spec("/x/status-hook.sh", "x");
        assert!(!remove_legacy_camel_key(&mut obj, "Stop", &markers));
        // PascalCase 键名与 legacy 相同（防御：本就全小写事件名无 twins）
        let mut obj2 = serde_json::Map::new();
        obj2.insert("stop".into(), serde_json::json!([our_entry("x")]));
        let (markers2, _) = bash_spec("/x/status-hook.sh", "x");
        assert!(!remove_legacy_camel_key(&mut obj2, "stop", &markers2));
        assert!(obj2.get("stop").is_some());
    }

    /// T1 扩展：helper 形态条目（command 为 helper 直启命令）同样命中我方判据
    /// ——旧键迁移对 bash→helper 迁移后的文件依然可达
    #[test]
    fn helper_form_entries_are_recognized_as_ours() {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "stop".into(),
            serde_json::json!([our_entry("C:/Users/u/.tuvis/bin/tuvis-hook-listener.exe")]),
        );
        let spec = HookCommandSpec {
            command: "C:/Users/u/.tuvis/bin/tuvis-hook-listener.exe".to_string(),
            command_windows: None,
            helper_path: Some(r"C:\Users\u\.tuvis\bin\tuvis-hook-listener.exe".to_string()),
        };
        assert!(remove_legacy_camel_key(
            &mut obj,
            "Stop",
            &ours_markers("/x/s", &spec)
        ));
        assert!(obj.get("stop").is_none(), "helper 形态旧键也必须移除");
    }

    /// 复评 P1-1 回归锁（2026-09-20）：纯存量 camelCase 文件（条目 command 与
    /// 当前完全一致、只有键是旧形态）必须被完整迁移为 PascalCase 键——旧实现
    /// 跨键移除计数误触 skip 守卫，六事件走完后落盘 {"hooks":{}}（迁空）。
    #[test]
    fn legacy_camel_full_migration_rebuilds_pascal_keys() {
        use super::register_hooks_in_file;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("hooks.json");
        let marker = "/fake-mam/hooks/status-hook.sh";
        let cmd = format!("bash {marker}");
        let legacy = serde_json::json!({"hooks": {
            "stop": [our_entry(&cmd)],
            "preToolUse": [our_entry(&cmd)],
        }});
        std::fs::write(&cfg, legacy.to_string()).unwrap();

        let (_, spec) = bash_spec(marker, &cmd);
        register_hooks_in_file(&cfg, &["Stop", "PreToolUse"], true, marker, &spec, &[]).unwrap();

        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let hooks = out.get("hooks").unwrap();
        assert!(
            hooks.get("Stop").is_some(),
            "PascalCase Stop 必须重建: {out}"
        );
        assert!(
            hooks.get("PreToolUse").is_some(),
            "PascalCase PreToolUse 必须重建: {out}"
        );
        assert!(
            hooks.get("stop").is_none() && hooks.get("preToolUse").is_none(),
            "旧 camelCase 键应移除: {out}"
        );
        assert!(
            std::fs::read_to_string(&cfg).unwrap().matches(&cmd).count() >= 2,
            "重建条目须携带当前命令"
        );
    }

    /// 复评 P1-2 回归锁（2026-09-20）：command 在场但事件键是旧 camelCase 形态
    /// → 未核验（须走注册迁移）；全期望键按形态在场 → 才核验跳过。
    #[test]
    fn hooks_file_verified_requires_event_key_form() {
        use super::hooks_file_verified;
        let script = "/x/status-hook.sh";
        let (_, spec) = bash_spec(script, "bash /x/status-hook.sh");
        let legacy = r#"{"hooks":{"stop":[{"hooks":[{"command":"bash /x/status-hook.sh"}]}]}}"#;
        let modern = r#"{"hooks":{"Stop":[{"hooks":[{"command":"bash /x/status-hook.sh"}]}]}}"#;
        // PascalCase 工具 + 旧 camel 键：command 在场也不得核验（迁移入口保持可达）
        assert!(!hooks_file_verified(
            legacy,
            script,
            &spec,
            &["Stop"],
            true,
            &[]
        ));
        // 全期望键在场：核验
        assert!(hooks_file_verified(
            modern,
            script,
            &spec,
            &["Stop"],
            true,
            &[]
        ));
        // 多事件任缺一键：不核验
        assert!(!hooks_file_verified(
            modern,
            script,
            &spec,
            &["Stop", "PreToolUse"],
            true,
            &[]
        ));
        // camelCase 形态工具按 camel 键核验（形态匹配即核验）
        assert!(hooks_file_verified(
            legacy,
            script,
            &spec,
            &["stop"],
            false,
            &[]
        ));
        // command 缺席：不核验
        let (_, other) = bash_spec(script, "bash /other.sh");
        assert!(!hooks_file_verified(
            modern,
            script,
            &other,
            &["Stop"],
            true,
            &[]
        ));
        // T2：带 matcher 的事件要求期望 matcher 在场——缺/漂移均不核验
        // （matcher 修复入口保持可达），matcher 命中才核验通过
        let notif_legacy = r#"{"hooks":{"Notification":[{"matcher":"","hooks":[{"command":"bash /x/status-hook.sh"}]}]}}"#;
        let notif_ok = r#"{"hooks":{"Notification":[{"matcher":"permission_prompt","hooks":[{"command":"bash /x/status-hook.sh"}]}]}}"#;
        assert!(!hooks_file_verified(
            notif_legacy,
            script,
            &spec,
            &["Notification"],
            true,
            &[("Notification", "permission_prompt")]
        ));
        assert!(hooks_file_verified(
            notif_ok,
            script,
            &spec,
            &["Notification"],
            true,
            &[("Notification", "permission_prompt")]
        ));
    }

    /// T1 存量迁移可达性：codex 规格下旧 bash 条目（command 与规格 command 完全
    /// 相同、仅缺 commandWindows）不得被判已核验——否则 commandWindows 迁移永不
    /// 触达（与 P1-2 键形态核验同一逻辑的 Windows 覆盖字段版）
    #[test]
    fn hooks_file_verified_requires_command_windows_when_spec_has_one() {
        use super::hooks_file_verified;
        let script = "/x/status-hook.sh";
        let legacy = r#"{"hooks":{"Stop":[{"hooks":[{"command":"bash /x/status-hook.sh"}]}]}}"#;
        let migrated = r#"{"hooks":{"Stop":[{"hooks":[{"command":"bash /x/status-hook.sh","commandWindows":"C:/u/.tuvis/bin/tuvis-hook-listener.exe"}]}]}}"#;
        let spec = HookCommandSpec {
            command: "bash /x/status-hook.sh".to_string(),
            command_windows: Some("C:/u/.tuvis/bin/tuvis-hook-listener.exe".to_string()),
            helper_path: Some(r"C:\u\.tuvis\bin\tuvis-hook-listener.exe".to_string()),
        };
        assert!(
            !hooks_file_verified(legacy, script, &spec, &["Stop"], true, &[]),
            "缺 commandWindows 的旧条目不得核验通过"
        );
        assert!(
            hooks_file_verified(migrated, script, &spec, &["Stop"], true, &[]),
            "commandWindows 齐备才核验通过"
        );
    }

    /// 2026-09-24 双注册残留核验（实机根因回归锁）：helper 条目在场但同事件下
    /// **另有**我方 bash 兜底条目 → 不得核验——旧判据（字符串 contains 规格命令）
    /// 会放行，残留 bash 后写覆盖 helper 富载荷，claude AUQ 被误判成审批。
    /// 收敛后（单条 helper）才核验通过；同条目内两条我方命令同样算残留。
    #[test]
    fn hooks_file_verified_rejects_duplicate_our_entries() {
        use super::hooks_file_verified;
        let script = "/u/.tuvis/hooks/status-hook.sh";
        let helper_cmd = "C:/u/.tuvis/bin/tuvis-hook-listener.exe";
        let spec = HookCommandSpec {
            command: helper_cmd.to_string(),
            command_windows: None,
            helper_path: Some(r"C:\u\.tuvis\bin\tuvis-hook-listener.exe".to_string()),
        };
        // 实机形态（2026-09-23 claude settings.json）：helper 条目 + bash 兜底条目并存
        let live = serde_json::json!({"hooks": {"PreToolUse": [
            { "matcher": "", "hooks": [{ "type": "command", "command": helper_cmd }] },
            { "matcher": "", "hooks": [{ "type": "command", "command": format!("bash {script}") }] },
        ]}});
        assert!(
            !hooks_file_verified(&live.to_string(), script, &spec, &["PreToolUse"], true, &[]),
            "我方条目两条并存不得核验（收敛入口必须可达）"
        );
        // 同一条目内两条我方命令：同样算残留
        let same_entry = serde_json::json!({"hooks": {"PreToolUse": [
            { "matcher": "", "hooks": [
                { "type": "command", "command": helper_cmd },
                { "type": "command", "command": format!("bash {script}") },
            ]},
        ]}});
        assert!(
            !hooks_file_verified(
                &same_entry.to_string(),
                script,
                &spec,
                &["PreToolUse"],
                true,
                &[]
            ),
            "同条目两条我方命令不得核验"
        );
        // 收敛形态（单条 helper）：核验通过
        let converged = serde_json::json!({"hooks": {"PreToolUse": [
            { "matcher": "", "hooks": [{ "type": "command", "command": helper_cmd }] },
        ]}});
        assert!(hooks_file_verified(
            &converged.to_string(),
            script,
            &spec,
            &["PreToolUse"],
            true,
            &[]
        ));
    }

    /// 2026-09-24 双注册残留收敛（注册侧回归锁）：helper + bash 并存 + 用户条目
    /// 混排的实机形态 → 注册一轮后必须收敛为**单条**我方命令（bash 移除、被掏空
    /// 条目整条删除、用户条目原样保留），且收敛结果通过核验（幂等）。
    #[test]
    fn register_hooks_prunes_duplicate_bash_residual_and_keeps_user_entries() {
        use super::{hooks_file_verified, register_hooks_in_file};
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("settings.json");
        let script = "/u/.tuvis/hooks/status-hook.sh";
        let helper_cmd = "C:/u/.tuvis/bin/tuvis-hook-listener.exe";
        let user_cmd = "node ~/my-own-hook.js";
        // 实机形态：helper（已等于规格）+ bash 兜底 + 用户条目，同一事件数组
        let live = serde_json::json!({"hooks": {"PreToolUse": [
            { "matcher": "", "hooks": [{ "type": "command", "command": helper_cmd }] },
            { "matcher": "", "hooks": [{ "type": "command", "command": format!("bash {script}") }] },
            { "matcher": "", "hooks": [{ "type": "command", "command": user_cmd }] },
        ]}});
        std::fs::write(&cfg, live.to_string()).unwrap();

        let spec = HookCommandSpec {
            command: helper_cmd.to_string(),
            command_windows: None,
            helper_path: Some(r"C:\u\.tuvis\bin\tuvis-hook-listener.exe".to_string()),
        };
        let (added, migrated) =
            register_hooks_in_file(&cfg, &["PreToolUse"], true, script, &spec, &[]).unwrap();
        assert_eq!(added, 0, "已有我方条目，不得再追加");
        assert!(migrated >= 2, "bash 改写 + 收敛移除都计入迁移：{migrated}");

        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let entries = out["hooks"]["PreToolUse"].as_array().unwrap();
        let ours: Vec<&str> = entries
            .iter()
            .flat_map(|e| e["hooks"].as_array().unwrap())
            .filter_map(|h| h["command"].as_str())
            .filter(|c| c.contains("status-hook.sh") || c.contains("tuvis-hook-listener"))
            .collect();
        assert_eq!(
            ours,
            vec![helper_cmd],
            "我方命令必须收敛为单条 helper：{out}"
        );
        assert!(
            entries.iter().any(|e| e["hooks"]
                .as_array()
                .is_some_and(|a| a.iter().any(|h| h["command"].as_str() == Some(user_cmd)))),
            "用户条目必须原样保留：{out}"
        );
        // 幂等：收敛后的文件通过核验（下一轮启动直接跳过）
        assert!(hooks_file_verified(
            &std::fs::read_to_string(&cfg).unwrap(),
            script,
            &spec,
            &["PreToolUse"],
            true,
            &[]
        ));
    }

    /// 收敛的混合条目面：我方命令与用户命令**同条目**混排时只掏我方命令，
    /// 用户命令留在原条目里（不整条删除）。
    #[test]
    fn prune_keeps_user_commands_inside_mixed_entries() {
        use super::register_hooks_in_file;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("settings.json");
        let script = "/u/.tuvis/hooks/status-hook.sh";
        let helper_cmd = "C:/u/.tuvis/bin/tuvis-hook-listener.exe";
        let user_cmd = "node ~/my-own-hook.js";
        let live = serde_json::json!({"hooks": {"Stop": [
            { "matcher": "", "hooks": [
                { "type": "command", "command": helper_cmd },
                { "type": "command", "command": user_cmd },
            ]},
            { "matcher": "", "hooks": [{ "type": "command", "command": format!("bash {script}") }] },
        ]}});
        std::fs::write(&cfg, live.to_string()).unwrap();

        let spec = HookCommandSpec {
            command: helper_cmd.to_string(),
            command_windows: None,
            helper_path: Some(r"C:\u\.tuvis\bin\tuvis-hook-listener.exe".to_string()),
        };
        register_hooks_in_file(&cfg, &["Stop"], true, script, &spec, &[]).unwrap();

        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let commands: Vec<&str> = out["hooks"]["Stop"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|e| e["hooks"].as_array().unwrap())
            .filter_map(|h| h["command"].as_str())
            .collect();
        assert_eq!(
            commands,
            vec![helper_cmd, user_cmd],
            "混合条目只掏我方命令、用户命令原地保留：{out}"
        );
    }
}

/// F3 实机验证（#[ignore]：显式实机跑，M9R ffi_hop 先例；**M1A 前置**）——
/// 注册后跑一次真实 codex 会话确认钩子真触发：
/// ① 本测试（`cargo test --lib monitor::hooks::codex_pascal -- --ignored`）：
///    按生产装配对真实 `~/.codex/hooks.json` 注册 codex 全部事件（PascalCase，
///    T2 起 8 键：六状态键 + PermissionRequest/Interrupt），
///    断言文件落盘 PascalCase 键 + 旧 camelCase 键被迁移清除；
/// ② 人工步骤（Mac 回传清单 C-16/C-17）：跑一次真实 codex 交互会话，确认
///    `~/.tuvis/events/<session_id>.json` 出现（hook 真触发；**须先在 TUI 内
///    /hooks 信任 兔维斯 钩子一次**——信任门见 C-17）。
/// 本机无 codex 时测试失败（前置自检 `codex --version`）。
#[test]
#[ignore = "实机验证：改写真实 ~/.codex/hooks.json（M1A 前置，显式 --ignored 跑）"]
fn codex_pascal_case_registration_real_machine() {
    use crate::adapter::AgentAdapter;

    // 前置自检：codex 在场
    // 灰1 同款：npm 全局 codex 在 Windows 是 .cmd 垫片，CreateProcess 只补 .exe——
    // 裸名 spawn 失败回退 `cmd /c codex`（与 approve.rs probe_cli_version 同源）
    let npm_dir = std::env::var("USERPROFILE")
        .map(|u| format!("{}\\AppData\\Roaming\\npm", u))
        .unwrap_or_default();
    let aug_path = |cmd: &mut std::process::Command| {
        let p = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{npm_dir};{p}"));
    };
    let spawn_codex = |args: &[&str]| -> std::io::Result<std::process::Output> {
        let mut bare = std::process::Command::new("codex");
        bare.args(args).stdin(std::process::Stdio::null());
        aug_path(&mut bare);
        bare.output().or_else(|_| {
            let mut sh = std::process::Command::new("cmd");
            sh.args(["/c", "codex"])
                .args(args)
                .stdin(std::process::Stdio::null());
            aug_path(&mut sh);
            sh.output()
        })
    };
    let ver = spawn_codex(&["--version"]).expect("codex 命令不可用——本测试需要实机安装 codex");
    assert!(ver.status.success(), "codex --version 失败");

    let adapter = crate::adapter::codex::CodexAdapter;
    let path = adapter
        .hook_config_path()
        .expect("codex 必须有 hooks 配置路径");
    let events = adapter.hook_events();
    let is_pascal = matches!(
        adapter.hook_event_case(),
        crate::adapter::HookEventCase::PascalCase
    );
    assert!(is_pascal, "F3 修复后 codex 必须是 PascalCase 注册形态");

    let script_path = ensure_hook_script();
    let helper = install_hook_listener_helper();
    let spec = hook_command_spec_for("codex", &script_path, helper.as_deref());
    register_hooks_for_tool(&path, &events, is_pascal, &spec, &[]).expect("codex hooks 注册失败");

    let raw = std::fs::read_to_string(&path).expect("hooks.json 应存在");
    let cfg: serde_json::Value = serde_json::from_str(&raw).expect("hooks.json 合法 JSON");
    let hooks = cfg
        .get("hooks")
        .and_then(|h| h.as_object())
        .expect("hooks 对象");
    for ev in events {
        assert!(
            hooks.get(ev).is_some(),
            "PascalCase 键 {ev} 必须在注册后出现：{}",
            hooks.keys().cloned().collect::<Vec<_>>().join(",")
        );
        let legacy: String = {
            let mut chars = ev.chars();
            let first = chars.next().unwrap().to_lowercase();
            first.chain(chars).collect()
        };
        assert!(
            hooks.get(&legacy).is_none(),
            "旧 camelCase 键 {legacy} 必须被 F3 迁移清除"
        );
    }
}

/// T2 事件真触发自检（#[ignore]：显式实机跑；**本任务只落测试代码不实跑，实跑归
/// T7**）——注册后跑一次真实 codex 会话，验证钩子真的触发且事件文件落盘。
///
/// 全程沙箱（零接触真实 ~/.codex 与 ~/.tuvis）：CODEX_HOME/TUVIS_HOME 均指 tempdir
/// （CODEX_HOME 是 codex 官方配置根重定向；TUVIS_HOME 重定向仅 debug 构建的 helper
/// 生效——hook_listener::app_data_home）。前置条件（任缺即 fail 并给指引）：
/// ① codex 已安装且已登录（`codex exec` 无头跑一回合）；② helper 已按 debug 构建
/// （`cargo build --bin tuvis-hook-listener --features hook-listener`）；③ 若历史
/// 会话已在 TUI 内 /hooks 信任过同 hash 钩子则免信任——否则 untrusted 钩子不触发，
/// 测试会以信任门提示失败（这正是 C-17 验收项的自动形态）。
#[test]
#[ignore = "实机验证：跑真实 codex exec 会话验证事件落盘（实跑归 T7；前置=debug helper + codex 登录 + 信任门已过）"]
fn codex_hook_events_really_fire_in_real_session() {
    use crate::adapter::AgentAdapter;

    // 前置自检：codex 在场
    // 灰1 同款垫片回退 + PATH 追加 npm 全局目录（后台/沙箱环境 PATH 常缺
    // %USERPROFILE%\AppData\Roaming\npm，codex.cmd 解析不到）
    let npm_dir = std::env::var("USERPROFILE")
        .map(|u| format!("{}\\AppData\\Roaming\\npm", u))
        .unwrap_or_default();
    let aug_path = |cmd: &mut std::process::Command| {
        let p = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{npm_dir};{p}"));
    };
    let spawn_codex = |args: &[&str]| -> std::io::Result<std::process::Output> {
        let mut bare = std::process::Command::new("codex");
        bare.args(args).stdin(std::process::Stdio::null());
        aug_path(&mut bare);
        bare.output().or_else(|_| {
            let mut sh = std::process::Command::new("cmd");
            sh.args(["/c", "codex"])
                .args(args)
                .stdin(std::process::Stdio::null());
            aug_path(&mut sh);
            sh.output()
        })
    };
    let ver = spawn_codex(&["--version"]).expect("codex 命令不可用——本测试需要实机安装 codex");
    assert!(ver.status.success(), "codex --version 失败");

    // helper 必须已构建（debug）：TUVIS_HOME 重定向仅 debug 生效，release helper 会
    // 把事件写进真实 ~/.tuvis——绝不接受
    let exe_name = if cfg!(windows) {
        "tuvis-hook-listener.exe"
    } else {
        "tuvis-hook-listener"
    };
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    let helper = target_dir.join("debug").join(exe_name);
    assert!(
        helper.is_file(),
        "helper 未构建：先跑 cargo build --bin tuvis-hook-listener --features hook-listener \
         （必须 debug 构建——TUVIS_HOME 重定向仅 debug 生效，release helper 会写真实 ~/.tuvis）"
    );

    // 沙箱：codex 配置根 / 兔维斯 数据根 / 工作目录 全部 tempdir
    let codex_home = tempfile::tempdir().unwrap();
    let mam_home = tempfile::tempdir().unwrap();
    let workdir = tempfile::tempdir().unwrap();

    // 注册：CODEX_HOME/hooks.json 按 codex 规格（helper 指向已构建 debug helper；
    // 脚本路径仅作 command 字段占位——Windows 由 commandWindows 承载，不落盘脚本）
    let fake_script = codex_home.path().join("status-hook.sh");
    let spec = hook_command_spec_for("codex", &fake_script, Some(&helper));
    let adapter = crate::adapter::codex::CodexAdapter;
    let events = adapter.hook_events();
    let hooks_json = codex_home.path().join("hooks.json");
    register_hooks_in_file(
        &hooks_json,
        &events,
        true,
        &fake_script.to_string_lossy(),
        &spec,
        &[],
    )
    .expect("沙箱 hooks.json 注册失败");

    // 跑真实 codex 无头会话（env 注入 CODEX_HOME/TUVIS_HOME，子进程继承）
    // exec 会话同样走垫片回退（spawn 失败 → cmd /c codex exec …）
    let mut bare_exec = std::process::Command::new("codex");
    bare_exec
        .args(["exec", "--skip-git-repo-check"])
        .arg("-C")
        .arg(workdir.path())
        .arg("Reply with the single word: ok")
        .env("CODEX_HOME", codex_home.path())
        .env("TUVIS_HOME", mam_home.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    aug_path(&mut bare_exec);
    let mut sh_exec = std::process::Command::new("cmd");
    sh_exec
        .args(["/c", "codex", "exec", "--skip-git-repo-check"])
        .arg("-C")
        .arg(workdir.path())
        .arg("Reply with the single word: ok")
        .env("CODEX_HOME", codex_home.path())
        .env("TUVIS_HOME", mam_home.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    aug_path(&mut sh_exec);
    let mut child = bare_exec
        .spawn()
        .or_else(|_| sh_exec.spawn())
        .expect("codex exec 启动失败（检查 codex 登录态与 npm 全局目录是否在 PATH）");

    // 轮询事件目录 ≤180s（SessionStart/UserPromptSubmit 等会话期事件即应落盘；
    // 等 codex 自然退出再判，避免误杀慢启动）
    let events_dir = mam_home.path().join(".tuvis").join("events");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let mut landed: Vec<std::path::PathBuf> = Vec::new();
    while std::time::Instant::now() < deadline {
        if let Ok(entries) = std::fs::read_dir(&events_dir) {
            landed = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect();
            if !landed.is_empty() {
                break;
            }
        }
        if let Ok(Some(_)) = child.try_wait() {
            // codex 已退出：再给 2s 余量后按落盘结果判
            std::thread::sleep(std::time::Duration::from_secs(2));
            if let Ok(entries) = std::fs::read_dir(&events_dir) {
                landed = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "json"))
                    .collect();
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    // kill 后必须 wait 回收（clippy zombie_processes；同时 try_wait 分支已自行
    // 收割，此处 wait 对已退出子进程幂等）
    let _ = child.kill();
    let _ = child.wait();

    assert!(
        !landed.is_empty(),
        "180s 内 ~/.tuvis/events 无事件文件落盘——钩子未触发。按序排查：\
         ① codex 信任门未过（TUI 内 /hooks 审阅并信任 兔维斯 钩子一次，C-17）；\
         ② codex 版本无 hooks 系统（<0.155）；③ codex exec 输出见上"
    );
    // 事件文件形态抽验：文件名即 session_id（白名单）、内容为读取侧格式
    for path in &landed {
        let sid = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        assert!(
            crate::monitor::hook_listener::session_id_allowed(sid),
            "落盘文件名必须是白名单 session_id: {sid:?}"
        );
        let body = std::fs::read_to_string(path).expect("事件文件可读");
        let v: serde_json::Value = serde_json::from_str(&body).expect("事件文件是合法 JSON");
        assert!(
            v["event"].as_str().is_some_and(|e| !e.is_empty()),
            "event 字段非空: {body}"
        );
    }
}

/// F8 实机自检（claude）：注册真实 helper 钩子 → 跑一次真实 claude 会话 →
/// 断言 **事件文件真落盘**（全链取证：注册形态 → CLI 触发 → helper 管道 →
/// `~/.tuvis/events/<session_id>.json`）。
///
/// 与 codex 版（[`codex_hook_events_really_fire_in_real_session`]）的三处差异，
/// 均为 claude 侧实机取证结论（2026-09-21）：
/// ① **沙箱靠 `--settings <file>` 而非 env**：claude 无 `CLAUDE_CONFIG_DIR` 语义
///    （实测该变量对 settings.json 定位无效），`--settings` 显式指向沙箱 JSON 是
///    零接触真实 `~/.claude` 的唯一干净路径；
/// ② **无信任门**：claude 不校验钩子来源（codex 0.155 的 untrusted 门是 codex 独有），
///    故本测试在裸环境即可全绿——这正是它与 codex 版最大的行为差；
/// ③ **print 模式（`-p`）不发 stdin 且不出发审批事件**（实测：`-p` 下 SessionStart
///    类钩子的 stdin 为空、PermissionRequest 不触发）——但 **SessionEnd 等生命周期
///    事件照常触发**且 stdin 完整，故本测试以「有事件落盘」为判据即可覆盖管道全链；
///    审批类事件的真触发归人工交互会话（验收清单 C-7/C-17 同族）。
///
/// 前置：claude 已安装（无需登录——实测未登录态钩子照常触发）；helper 已 debug
/// 构建（TUVIS_HOME 重定向仅 debug 生效，release helper 会写真实 ~/.tuvis）。
#[test]
#[ignore = "实机验证：跑真实 claude 会话验证事件落盘（前置=debug helper；claude 无需登录）"]
fn claude_hook_events_really_fire_in_real_session() {
    run_live_event_check(LiveTool::Claude);
}

/// F8 实机自检（kimi）：注册真实 helper 钩子 → 跑一次真实 kimi 会话 → 断言事件落盘。
///
/// kimi 侧四处实机取证结论（2026-09-21，全部并入 F8 台账）：
/// ① **沙箱靠 `KIMI_CODE_HOME`**（官方数据根重定向，config.toml 随根走）——但
///    **必须带可用模型配置**：空根下 kimi 直接 `No model configured` 退出、钩子
///    根本不进（实测），故本测试**复制真实 `~/.kimi-code/config.toml` 到沙箱**后
///    追加 `[[hooks]]`（只读复制、不写真实文件；config 内含 provider key，仅本地
///    拷贝不做任何外传，测试结束随 tempdir 回收）；
/// ② **session_id 是 `session_<uuid>`**（下划线前缀）——helper 白名单 F8 前拒收
///    该形态，kimi 事件曾全量静默丢弃（见 `hook_listener::session_id_allowed`）；
///    本测试即该修复的端到端回归锁；
/// ③ **stdin JSON 三家同形**（实测 kimi `-p` 模式：hook_event_name/session_id/cwd
///    齐备，与 claude/codex 同管道）——helper 薄管道零特判即兼容；
/// ④ **审批事件在无头模式不触发**（实测 `-p` 下 PermissionRequest/PermissionResult
///    静默，仅 SessionStart/UserPromptSubmit/Stop 触发）——故本测试**额外注册三个
///    生命周期事件**作为管道探针（kimi 生产注册面仍只有两个审批事件，不动），
///    审批事件的真触发归人工交互会话（验收清单三家矩阵）。
///
/// 前置：kimi 已安装且 `~/.kimi-code/config.toml` 有可用模型（否则沙箱复制后仍
/// `No model configured`，测试以清晰提示失败）；helper 已 debug 构建。
#[test]
#[ignore = "实机验证：跑真实 kimi 会话验证事件落盘（前置=debug helper + kimi 可用模型配置）"]
fn kimi_hook_events_really_fire_in_real_session() {
    run_live_event_check(LiveTool::Kimi);
}

/// F8 实机自检目标工具（两家共用同一取证骨架：沙箱装配 → 注册 → 跑会话 → 判落盘）
#[cfg(test)]
#[derive(Clone, Copy)]
enum LiveTool {
    Claude,
    Kimi,
}

#[cfg(test)]
impl LiveTool {
    fn tool_id(self) -> &'static str {
        match self {
            LiveTool::Claude => "claude",
            LiveTool::Kimi => "kimi",
        }
    }
    /// CLI 可执行名（PATH 上的入口；Windows 下 claude/kimi 均为 .cmd/裸 exe 形态）
    fn cli(self) -> &'static str {
        self.tool_id()
    }
    /// print 模式单回合命令（无头跑一回合即退；两家参数形态实测同构）
    fn print_args(self) -> Vec<&'static str> {
        vec!["-p", "Reply with the single word: ok"]
    }
}

/// 实机取证骨架（两家共用）：tempdir 沙箱（配置根 / 兔维斯 数据根 / 工作目录）→
/// 按生产规格注册全部事件 → spawn 真实 CLI 无头会话（env 注入沙箱根）→ 轮询
/// events 目录 → 断言落盘 + 形态合法。零接触真实 `~/.tuvis`（TUVIS_HOME 重定向）与
/// 真实工具配置（claude `--settings` / kimi 沙箱 KIMI_CODE_HOME）。
#[cfg(test)]
fn run_live_event_check(tool: LiveTool) {
    use crate::adapter::AgentAdapter;

    // 前置自检：CLI 在场（npm 全局目录补 PATH——后台/沙箱环境常缺）
    let npm_dir = std::env::var("USERPROFILE")
        .map(|u| format!("{}\\AppData\\Roaming\\npm", u))
        .unwrap_or_default();
    let aug_path = move |cmd: &mut std::process::Command| {
        let p = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{npm_dir};{p}"));
    };
    let spawn_cli = |args: &[&str]| -> std::io::Result<std::process::Output> {
        let mut bare = std::process::Command::new(tool.cli());
        bare.args(args).stdin(std::process::Stdio::null());
        aug_path(&mut bare);
        let out = bare.output();
        if out.is_ok() {
            return out;
        }
        // .cmd 垫片回退（CreateProcess 不解析 .cmd；codex 版同款教训）
        let mut sh = std::process::Command::new("cmd");
        sh.args(["/c", tool.cli()])
            .args(args)
            .stdin(std::process::Stdio::null());
        aug_path(&mut sh);
        sh.output()
    };
    let ver = spawn_cli(&["--version"])
        .unwrap_or_else(|e| panic!("{} 命令不可用（本测试需实机安装）：{e}", tool.cli()));
    assert!(ver.status.success(), "{} --version 失败", tool.cli());

    // helper 必须已 debug 构建（TUVIS_HOME 重定向仅 debug 生效）
    let exe_name = if cfg!(windows) {
        "tuvis-hook-listener.exe"
    } else {
        "tuvis-hook-listener"
    };
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    let helper = target_dir.join("debug").join(exe_name);
    assert!(
        helper.is_file(),
        "helper 未构建：先跑 cargo build --bin tuvis-hook-listener --features hook-listener \
         （必须 debug 构建——TUVIS_HOME 重定向仅 debug 生效）"
    );

    let cfg_home = tempfile::tempdir().unwrap();
    let mam_home = tempfile::tempdir().unwrap();
    let workdir = tempfile::tempdir().unwrap();
    let adapter: &dyn AgentAdapter = match tool {
        LiveTool::Claude => &crate::adapter::claude::ClaudeAdapter,
        LiveTool::Kimi => &crate::adapter::kimi::KimiAdapter,
    };
    let events = adapter.hook_events();

    // ---- 注册：按生产规格（claude JSON / kimi TOML），helper 指向已构建实体 ----
    // claude 的注册目标不是 hooks 配置路径（settings.json）而是 --settings 文件；
    // kimi 的注册目标即沙箱 config.toml
    let settings_path = match tool {
        LiveTool::Claude => cfg_home.path().join("settings.json"),
        // kimi：复制真实 config.toml（含可用模型）后追加 [[hooks]]
        LiveTool::Kimi => {
            let real = dirs::home_dir()
                .unwrap_or_default()
                .join(".kimi-code")
                .join("config.toml");
            let dst = cfg_home.path().join("config.toml");
            let real_content = std::fs::read_to_string(&real).unwrap_or_else(|e| {
                panic!(
                    "读不到真实 kimi 配置 {}（前置：kimi 已装且有可用模型）：{e}",
                    real.display()
                )
            });
            std::fs::write(&dst, real_content).unwrap();
            dst
        }
    };
    let fake_script = cfg_home.path().join("status-hook.sh");
    let spec = hook_command_spec_for(tool.tool_id(), &fake_script, Some(&helper));
    match tool {
        LiveTool::Claude => {
            let matchers: Vec<(&str, &str)> = events
                .iter()
                .filter_map(|e| adapter.hook_event_matcher(e).map(|m| (*e, m)))
                .collect();
            register_hooks_for_tool(&settings_path, &events, true, &spec, &matchers)
                .expect("claude 沙箱注册失败");
        }
        LiveTool::Kimi => {
            // 探针事件并入（见 kimi 测试 doc ④）：审批事件无头模式不触发，注册面
            // 补三个生命周期事件做管道取证；生产注册面（hook_events）不变
            let mut probe: Vec<&str> = events.clone();
            for extra in ["SessionStart", "UserPromptSubmit", "Stop"] {
                if !probe.contains(&extra) {
                    probe.push(extra);
                }
            }
            register_kimi_hooks_for_tool(&settings_path, &probe, &spec).expect("kimi 沙箱注册失败");
        }
    }

    // ---- 跑真实无头会话（沙箱 env 注入）----
    let args = tool.print_args();
    let mut bare = std::process::Command::new(tool.cli());
    bare.args(&args)
        .env("TUVIS_HOME", mam_home.path())
        .env("KIMI_CODE_HOME", cfg_home.path())
        .current_dir(workdir.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let LiveTool::Claude = tool {
        bare.arg("--settings").arg(&settings_path);
    }
    aug_path(&mut bare);
    let mut sh = std::process::Command::new("cmd");
    sh.args(["/c", tool.cli()])
        .args(&args)
        .env("TUVIS_HOME", mam_home.path())
        .env("KIMI_CODE_HOME", cfg_home.path())
        .current_dir(workdir.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let LiveTool::Claude = tool {
        sh.arg("--settings").arg(&settings_path);
    }
    aug_path(&mut sh);
    let mut child = bare
        .spawn()
        .or_else(|_| sh.spawn())
        .unwrap_or_else(|e| panic!("{} 无头会话启动失败：{e}", tool.cli()));

    // ---- 轮询事件目录 ≤180s（与 codex 版同预算；会话自然退出后再判）----
    let events_dir = mam_home.path().join(".tuvis").join("events");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let mut landed: Vec<std::path::PathBuf> = Vec::new();
    let mut early_exit = false;
    let mut cli_output = String::new();
    while std::time::Instant::now() < deadline {
        if let Ok(entries) = std::fs::read_dir(&events_dir) {
            landed = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect();
            if !landed.is_empty() {
                break;
            }
        }
        if let Ok(Some(_)) = child.try_wait() {
            early_exit = true;
            // 会话已退出：再给 2s 余量后按落盘结果判
            std::thread::sleep(std::time::Duration::from_secs(2));
            if let Ok(entries) = std::fs::read_dir(&events_dir) {
                landed = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "json"))
                    .collect();
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    // 失败时给出 CLI 输出（kimi 的 No model configured 等前置问题一眼可辨）
    if landed.is_empty() {
        if let Ok(out) = child.wait_with_output() {
            cli_output = String::from_utf8_lossy(&out.stdout)
                .chars()
                .take(600)
                .collect();
        }
    } else {
        let _ = child.kill();
        let _ = child.wait();
    }

    let hint = match tool {
        LiveTool::Claude => {
            "排查：① claude 版本无 hooks 系统；② --settings 路径未被接受".to_string()
        }
        LiveTool::Kimi => format!(
            "排查：① 沙箱 config.toml 缺可用模型（复制自真实配置，见前置）；\
             ② kimi 版本无 [[hooks]] 支持；③ CLI 输出：{cli_output}"
        ),
    };
    assert!(
        !landed.is_empty(),
        "180s 内 ~/.tuvis/events 无事件文件落盘——{} 的钩子未触发（early_exit={early_exit}）。{hint}",
        tool.cli()
    );
    // 事件文件形态抽验：文件名即 session_id（白名单）、内容为读取侧格式
    for path in &landed {
        let sid = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        assert!(
            crate::monitor::hook_listener::session_id_allowed(sid),
            "落盘文件名必须是白名单 session_id: {sid:?}"
        );
        if matches!(tool, LiveTool::Kimi) {
            assert!(
                sid.starts_with("session_"),
                "kimi session_id 应为 session_<uuid> 形态（F8 实机取证）：{sid:?}"
            );
        }
        let body = std::fs::read_to_string(path).expect("事件文件可读");
        let v: serde_json::Value = serde_json::from_str(&body).expect("事件文件是合法 JSON");
        assert!(
            v["event"].as_str().is_some_and(|e| !e.is_empty()),
            "event 字段非空: {body}"
        );
    }
}

/// 批次丙 T1 实机自检（claude）：跑一次**交互式**沙箱会话驱动 AskUserQuestion，
/// 断言真实 Notification payload 的 `message` 落盘、并记录它与真实审批的判别力。
///
/// 与 [`claude_hook_events_really_fire_in_real_session`] 的差异：那条走 `-p` 无头
/// （只验管道通；审批/问答类事件在无头模式不发），本条必须**交互式 TUI**——因为
/// 只有真实待答才发 `Notification(permission_prompt)`。故本测试是**半自动**的：
/// 它装配沙箱 + 拉起交互式 claude + 注入一轮提示 + 轮询事件目录，最后由**人**在
/// 弹出的问题 UI 上作答/取消（或测试超时后 taskkill 清场）。
///
/// **实测结论（2026-09-21，本测试的取证来源）**：claude 对 AskUserQuestion 待答的
/// 事件序是 `PreToolUse(AUQ)` → `PermissionRequest(AUQ，带 tool_name+tool_input)`
/// → `Notification(permission_prompt，message="Claude needs your permission")`；
/// **真实审批**（如 Write）的序与字段完全同形，Notification.message 与前者
/// **逐字相同**——故 message 不具判别力，判据必须落在 tool_name 上
/// （adapter::is_question_entry_event）。完整档案：
/// research/refs/phase2-消息注入/2026-09-21-claude-notification-message-取证.md
///
/// 全程沙箱（`--settings` + TUVIS_HOME 重定向，零接触真实 `~/.claude` 与 `~/.tuvis`）。
/// 前置：claude 已安装；helper 已 debug 构建（TUVIS_HOME 重定向仅 debug 生效）。
#[test]
#[ignore = "实机验证：交互式 claude 会话驱动 AskUserQuestion，取证 Notification.message 原文（前置=debug helper + claude 已装；需人工作答）"]
fn claude_notification_message_really_fires_in_real_session() {
    // 前置：claude 在场（npm 全局目录补 PATH——后台/沙箱环境常缺 .cmd 垫片）
    let npm_dir = std::env::var("USERPROFILE")
        .map(|u| format!("{}\\AppData\\Roaming\\npm", u))
        .unwrap_or_default();
    let aug_path = move |cmd: &mut std::process::Command| {
        let p = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{npm_dir};{p}"));
    };
    // 启动器脚本里也要用（conhost 子进程不经过 aug_path）——单独留存一份
    let npm_dir_for_launcher = std::env::var("USERPROFILE")
        .map(|u| format!("{}\\AppData\\Roaming\\npm", u))
        .unwrap_or_default();
    let spawn_cli = |args: &[&str]| -> std::io::Result<std::process::Output> {
        let mut bare = std::process::Command::new("claude");
        bare.args(args).stdin(std::process::Stdio::null());
        aug_path(&mut bare);
        let out = bare.output();
        if out.is_ok() {
            return out;
        }
        let mut sh = std::process::Command::new("cmd");
        sh.args(["/c", "claude"])
            .args(args)
            .stdin(std::process::Stdio::null());
        aug_path(&mut sh);
        sh.output()
    };
    let ver = spawn_cli(&["--version"]).expect("claude 命令不可用——本测试需实机安装");
    assert!(ver.status.success(), "claude --version 失败");

    // helper 必须已 debug 构建（TUVIS_HOME 重定向仅 debug 生效）
    let exe_name = if cfg!(windows) {
        "tuvis-hook-listener.exe"
    } else {
        "tuvis-hook-listener"
    };
    let target_dir = std::env::var("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    let helper = target_dir.join("debug").join(exe_name);
    assert!(
        helper.is_file(),
        "helper 未构建：先跑 cargo build --bin tuvis-hook-listener --features hook-listener \
         （必须 debug 构建——TUVIS_HOME 重定向仅 debug 生效）"
    );

    // 沙箱：settings（空 matcher 收全量 Notification，便于取证）+ 兔维斯 数据根 + 工作目录。
    // **工作目录固定**（非 tempdir）：claude 的工作区信任门按**工程路径**记在真实
    // `~/.claude.json`，tempdir 每次变名 → 永远过不了门。固定路径使「信任一次、
    // 之后每次可跑」（与 codex 版的信任门处置同一先例：首次失败给出信任指引，这
    // 正是 C-17 验收项的自动形态）
    let cfg_home = tempfile::tempdir().unwrap();
    let mam_home = tempfile::tempdir().unwrap();
    let workdir = std::path::PathBuf::from(std::env::var("TEMP").unwrap_or_else(|_| ".".into()))
        .join("mam-t1-live-notif")
        .join("proj");
    std::fs::create_dir_all(&workdir).expect("固定探测工作目录创建失败");
    let settings_path = cfg_home.path().join("settings.json");
    let fake_script = cfg_home.path().join("status-hook.sh");
    let spec = hook_command_spec_for("claude", &fake_script, Some(&helper));
    let mut hooks = serde_json::Map::new();
    for ev in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "Stop",
    ] {
        hooks.insert(
            ev.to_string(),
            serde_json::json!([{ "matcher": "", "hooks": [{ "type": "command", "command": spec.command }] }]),
        );
    }
    // Notification / PermissionRequest 用**空 matcher**（生产是 permission_prompt；
    // 取证要收全量，判据面才完整）
    for ev in ["Notification", "PermissionRequest"] {
        hooks.insert(
            ev.to_string(),
            serde_json::json!([{ "matcher": "", "hooks": [{ "type": "command", "command": spec.command }] }]),
        );
    }
    std::fs::write(
        &settings_path,
        serde_json::to_string_pretty(&serde_json::json!({ "hooks": hooks })).unwrap(),
    )
    .unwrap();

    // 拉起交互式 TUI（**不能**用 `-p`：实测无头模式根本不提供 AskUserQuestion 工具）。
    //
    // **启动形态的两个实机坑（本测试的教训）**：
    // ① Rust `Command::args` 会把整条命令行当**单个参数**加引号 →
    //    `cmd /k "<整条命令>"` 被当字面 token，claude 收不到参数。故用 `.cmd` 启动器
    //    把引号面收敛到一个路径（`cmd /k <launcher>`）；
    // ② Rust 直接 spawn `conhost.exe` 会**附着到测试进程自己的控制台**（TUI 转义
    //    序列泻进调用方终端）且 claude 拿不到干净 TTY。故经 PowerShell
    //    `Start-Process` 拉起（它创建独立控制台窗口，是探测套件验证过的路径）。
    //
    // 该 PowerShell 进程立即返回（-PassThru 仅用于记录 PID），claude 在独立控制台
    // 里跑；清场按「窗口标题/命令行匹配本测试沙箱路径」精确杀，不碰其他会话。
    let prompt =
        "Use the AskUserQuestion tool to ask which fruit I prefer, one question, two options.";
    let launcher = cfg_home.path().join("launch.cmd");
    // 启动器内**必须**先补 PATH（npm 全局目录放前面）：后台/cargo 环境常缺
    // `%USERPROFILE%\AppData\Roaming\npm`，`.cmd` 垫片解析不到 → claude 静默起不来
    std::fs::write(
        &launcher,
        format!(
            "@echo off\r\nset \"PATH={npm_dir_for_launcher};%PATH%\"\r\nclaude \"{prompt}\" --settings \"{}\"\r\n",
            settings_path.to_string_lossy()
        ),
    )
    .unwrap();
    let ps = format!(
        "$env:TUVIS_HOME='{}'; Start-Process -FilePath 'conhost.exe' -ArgumentList @('cmd.exe','/k','{}') -WorkingDirectory '{}'",
        mam_home.path().to_string_lossy(),
        launcher.to_string_lossy(),
        workdir.to_string_lossy(),
    );
    let ps_out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("powershell 不可用（本测试需 Windows + PowerShell 拉起独立控制台）");
    assert!(
        ps_out.status.success(),
        "conhost 拉起失败：{}",
        String::from_utf8_lossy(&ps_out.stderr)
    );

    // 轮询事件目录 ≤240s：等 Notification 落盘（claude 冷启动 + 模型回合 ≈ 30s；
    // 预算留足慢模型）。命中即停——问题 UI 保持 pending，不需要人工作答。
    //
    // **记录所有观察到的版本**（不只看第一条）：本沙箱的 claude 会**同时**读沙箱
    // `--settings` 与用户真实 `~/.claude/settings.json`，后者若也注册了 兔维斯 钩子，
    // 就会出现**两个 helper 写同一个事件文件**（生产 helper 是 release 语义、无视
    // TUVIS_HOME，但它与沙箱 helper 可能落到不同目录；同目录时后写者胜）。故本测试
    // 对事件文件的**任一版本**做断言，而非假定唯一写者。
    let events_dir = mam_home.path().join(".tuvis").join("events");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(240);
    let mut seen: Vec<String> = Vec::new();
    while std::time::Instant::now() < deadline {
        if let Ok(entries) = std::fs::read_dir(&events_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "json") {
                    if let Ok(body) = std::fs::read_to_string(&p) {
                        if body.contains("\"event\":\"Notification\"") && !seen.contains(&body) {
                            seen.push(body);
                        }
                    }
                }
            }
        }
        // 停条件：Notification 已落盘即可停（承接版归属见文末说明，不作断言）
        if !seen.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    // 清场（八条铁律 6）：只杀本轮沙箱的 claude/cmd——按**命令行含本次 cfg 目录**
    // 精确匹配（每个测试用例的 tempdir 唯一），绝不碰用户自己的终端/会话
    let cfg_dir = cfg_home.path().to_string_lossy().replace('/', "\\");
    let kill_ps = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='claude.exe'\" | Where-Object {{ $_.CommandLine -like '*{cfg_dir}*' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}; \
         Get-CimInstance Win32_Process -Filter \"Name='cmd.exe'\" | Where-Object {{ $_.CommandLine -like '*{cfg_dir}*' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}"
    );
    let _ = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &kill_ps,
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    let body = seen
        .iter()
        .find(|b| b.contains("\"tool_name\":\"AskUserQuestion\""))
        .or_else(|| seen.first())
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "240s 内无 Notification 事件落盘——交互式会话未产生待答。\
                 排查：① conhost/cmd 未能拉起 claude（本测试需真实控制台）；\
                 ② claude 工作区信任门拦住了首轮（沙箱工程目录首次进入会弹信任提示，\
                 需先在真实 ~/.claude.json 的 projects 段预信任该目录）；\
                 ③ claude 版本无 Notification 钩子；④ 模型太慢（加大超时预算）"
            )
        });
    let v: serde_json::Value = serde_json::from_str(&body).expect("事件文件是合法 JSON");
    assert_eq!(v["event"], "Notification");
    // 实测锚点：message 原文（实机取证锚点；若 claude 改文案，此断言失败即提示
    // 需复核判据面——**判据本身不依赖该文案**，见测试 doc）
    assert_eq!(
        v["message"], "Claude needs your permission",
        "Notification.message 原文（实机取证锚点）: {body}"
    );
    // 判别力断言：message 不含工具名 → 单凭 message 无法判问答（这正是 T1 把判据
    // 落在 tool_name 上的实测依据）
    assert!(
        !v["message"]
            .as_str()
            .unwrap_or("")
            .contains(crate::monitor::hook_listener::ASK_USER_QUESTION_TOOL),
        "message 不得含工具名（否则可用它判问答；实机已证不含）: {body}"
    );
    // **T1 承接面**：本测试**不断言**承接结果——原因（实机发现的真实约束，属 T2
    // 范围）：用户的真实 `~/.claude/settings.json` 也注册了 兔维斯 钩子，claude 会把
    // `--settings` 与真实 settings **合并**触发，于是**两个 helper 写同一个事件文件**
    // （生产 helper 若为 debug 构建会同样认 TUVIS_HOME → 落同一沙箱目录），后写者胜。
    // 部署的 helper 滞后于本源码时，承接版会被覆盖成非承接版 → 断言必然 flaky。
    //
    // 承接的确定性验证在别处，且更可靠：
    // ① 单元/bin 测试（hook_listener::tests::notification_carries_forward_*、
    //    bin 的 run_carries_forward_pending_question_fields_into_notification）；
    // ② 取证档案里的**真实 payload 回放**（stdin-raw 提取原文 → 重放 → 承接生效）。
    // 此处只把观察到的版本全部打印出来，作为部署状态的诊断依据（若全部版本都缺
    // tool_name，说明生产 helper 未同步，正是 T2 要落实的事）。
    eprintln!(
        "[T1] 观察到的 Notification 事件版本数={}，版本列表：",
        seen.len()
    );
    for b in &seen {
        eprintln!("[T1]   {b}");
    }
    if !seen.iter().any(|b| b.contains("AskUserQuestion")) {
        eprintln!(
            "[T1] 警告：所有版本都未承接 AUQ 工具名——请确认生产 helper \
             （~/.tuvis/bin/tuvis-hook-listener.exe）已同步到含承接窗的版本（T2 职责）"
        );
    }
}

/// 批次丙 T2 实机自检：**部署链路**端到端——PreToolUse(AUQ) 载荷经**部署的**
/// `~/.tuvis/bin/tuvis-hook-listener.exe` 落盘，带 `tool_name` + `tool_input`。
///
/// 这是批次乙遗留的未验段：既有实机测试（`claude_hook_events_really_fire_*` 家族）
/// 全部把 helper 指向 **target/debug 的构建产物**，从未验证过 `~/.tuvis/bin/` 里
/// **部署的那一份**。而部署滞后正是图2/图3 的根因 2（`~/.tuvis/bin` 为 00:45 旧构建，
/// 事件无 tool_name → 问答分支永不识别）。
///
/// # 本测试断言什么
///
/// 1. 部署的 helper 存在（`~/.tuvis/bin/`）且**产物不旧于源码**（mtime 晚于本文件
///    所在 crate 的 Cargo.toml——粗粒度但足以捕获「旧构建」这一类真实故障）；
/// 2. 用**真实 AUQ payload**（形态取自 T1 实机取证的原始 stdin）经部署的 helper
///    回放 → 事件文件带 `tool_name="AskUserQuestion"` 且 `tool_input` 可解析出
///    questions。
///
/// # 为何是「回放」而非「拉起真实会话」
///
/// 真实会话驱动 AUQ 需要交互式 TUI + 人工作答（见 T1 测试），而本测试要验的是
/// **部署的那份二进制**——把真实 payload 喂给它，验的正是「部署产物的载荷能力」
/// 这一段链路（会话→helper 的那一段已由 T1 测试与通道 A 覆盖）。两段合起来即
/// 通道 A 端到端。
///
/// # 隔离与纪律（八条铁律）
///
/// 部署的 helper 是 **release 语义**（`app_data_home()` 的 TUVIS_HOME 重定向仅
/// `#[cfg(debug_assertions)]` 生效）——若它恰好是 debug 构建则认 TUVIS_HOME，若为
/// release 则写**真实** `~/.tuvis/events/`。为不污染真实目录，本测试用**专属探针
/// session_id**（`mam-t2-selftest-<pid>`）并在**测试末尾删除自己那一个文件**
/// （单点删除，绝不触碰其他事件文件）；这正是 T1 探测档案用过的处置纪律。
///
/// 前置：应用已启动过一次（`ensure_hook_script` → `install_helper_bin` 完成部署），
/// 或手动 `cp target/debug/tuvis-hook-listener.exe ~/.tuvis/bin/`。
#[test]
#[ignore = "实机验证：部署的 helper（~/.tuvis/bin）载荷能力——真实 AUQ payload 回放（前置=已部署）"]
fn deployed_helper_writes_question_channel_payload() {
    let exe_name = if cfg!(windows) {
        "tuvis-hook-listener.exe"
    } else {
        "tuvis-hook-listener"
    };
    let home = dirs::home_dir().expect("home_dir 可用");
    let deployed = home.join(".tuvis").join("bin").join(exe_name);
    assert!(
        deployed.is_file(),
        "部署的 helper 不在场：{}——先启动一次应用（ensure_hook_script 会安装），\
         或 cargo build --bin tuvis-hook-listener --features hook-listener 后手动 cp",
        deployed.display()
    );

    // 部署新鲜度：helper mtime 不应早于本 crate 的 Cargo.toml（粗粒度陈旧检测）
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let mtime = |p: &std::path::Path| -> Option<std::time::SystemTime> {
        std::fs::metadata(p).ok().and_then(|m| m.modified().ok())
    };
    if let (Some(dep_m), Some(src_m)) = (mtime(&deployed), mtime(&manifest)) {
        assert!(
            dep_m >= src_m,
            "部署的 helper（{}）早于源码 Cargo.toml（{}）——疑似旧构建（图2/图3 根因 2）。\
             重构建后重启应用，或手动 cp 覆盖",
            deployed.display(),
            manifest.display()
        );
    }

    // 真实 AUQ payload（形态取自 T1 实机取证的原始 stdin：PreToolUse ∧ AUQ ∧
    // 完整 tool_input.questions）
    let sid = format!("mam-t2-selftest-{}", std::process::id());
    let payload = format!(
        concat!(
            r#"{{"session_id":"{sid}","hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","cwd":"/w","#,
            r#""tool_input":{{"questions":[{{"header":"Next step","multiSelect":false,"#,
            r#""options":[{{"description":"d","label":"Tool demo"}}],"#,
            r#""question":"What would you like to do next?"}}]}}}}"#
        ),
        sid = sid
    );

    let out = std::process::Command::new(&deployed)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .expect("stdin 管道")
                .write_all(payload.as_bytes())?;
            child.wait_with_output()
        })
        .unwrap_or_else(|e| panic!("部署的 helper 执行失败：{e}"));

    // 红线 1 回归：helper 必须 exit 0 且 stdout 为空（codex 侧 exit≠0 会被当 Deny）
    assert!(
        out.status.success(),
        "部署的 helper 必须 exit 0（红线 1）；stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "部署的 helper 必须零 stdout（红线 1）；got={:?}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 事件文件定位：debug 构建认 TUVIS_HOME（未设则真实目录）；release 恒真实目录。
    // 两个候选都探，命中即用；测试末尾单点删除自己那一个
    let real_dir = home.join(".tuvis").join("events");
    let candidates = [real_dir.clone()];
    let mut body = None;
    let mut found_path = None;
    for dir in &candidates {
        let p = dir.join(format!("{sid}.json"));
        if let Ok(b) = std::fs::read_to_string(&p) {
            body = Some(b);
            found_path = Some(p);
            break;
        }
    }
    let body = body.unwrap_or_else(|| {
        panic!(
            "部署的 helper 未产出事件文件（查过：{}）——部署产物可能不是本构建",
            candidates
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    });
    let v: serde_json::Value = serde_json::from_str(&body).expect("事件文件是合法 JSON");
    assert_eq!(
        v["tool_name"], "AskUserQuestion",
        "部署的 helper 必须携带 tool_name（T8 载荷能力）: {body}"
    );
    let ti: serde_json::Value =
        serde_json::from_str(v["tool_input"].as_str().expect("tool_input 为 JSON 串"))
            .expect("tool_input 可解析");
    assert_eq!(
        ti["questions"][0]["options"][0]["label"], "Tool demo",
        "tool_input 必须含完整 questions 载荷（问答卡通道 A 的数据源）: {body}"
    );

    // 清场：单点删除本次探针事件文件（绝不触碰其他文件）
    if let Some(p) = found_path {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::{helper_command_for, hook_command_for, hook_command_spec_for_impl};
    use std::path::Path;

    #[test]
    fn claude_unix_uses_helper_when_present_and_falls_back_to_bash_when_absent() {
        let script = Path::new("/Users/u/.tuvis/hooks/status-hook.sh");
        let helper = Path::new("/Users/u/.tuvis/bin/tuvis-hook-listener");

        let with_helper = hook_command_spec_for_impl("claude", script, Some(helper), false);
        assert_eq!(with_helper.command, helper_command_for(helper));
        assert_eq!(with_helper.command_windows, None);
        assert!(with_helper.helper_path.is_some());

        let without_helper = hook_command_spec_for_impl("claude", script, None, false);
        assert_eq!(without_helper.command, hook_command_for(script));
        assert_eq!(without_helper.helper_path, None);

        let codex_unix = hook_command_spec_for_impl("codex", script, Some(helper), false);
        assert_eq!(codex_unix.command, hook_command_for(script));
        assert_eq!(codex_unix.command_windows, None);
    }
}

/// T1 命令规格纯决策（windows_semantics 显式驱动，双平台语义任意平台可测）
#[cfg(test)]
mod helper_command_spec_tests {
    use super::{helper_command_for, hook_command_spec_for_impl};

    const SCRIPT: &str = r"C:\Users\u\.tuvis\hooks\status-hook.sh";
    const HELPER: &str = r"C:\Users\u\.tuvis\bin\tuvis-hook-listener.exe";

    #[test]
    fn helper_command_normalizes_slashes_and_quotes_spaces() {
        // 与 quote_bash_command 同一套实证结论（正斜杠两层安全 + 含空格保引号），
        // 去掉 bash 前缀——直启形态
        assert_eq!(
            helper_command_for(std::path::Path::new(HELPER)),
            "C:/Users/u/.tuvis/bin/tuvis-hook-listener.exe"
        );
        assert_eq!(
            helper_command_for(std::path::Path::new(
                r"C:\Users\John Doe\.tuvis\bin\tuvis-hook-listener.exe"
            )),
            "\"C:/Users/John Doe/.tuvis/bin/tuvis-hook-listener.exe\""
        );
    }

    #[test]
    fn claude_windows_semantics_spawns_helper_directly() {
        let spec = hook_command_spec_for_impl(
            "claude",
            std::path::Path::new(SCRIPT),
            Some(std::path::Path::new(HELPER)),
            true,
        );
        assert_eq!(
            spec.command, "C:/Users/u/.tuvis/bin/tuvis-hook-listener.exe",
            "claude 的 command 必须直启 helper（零 shell 依赖）"
        );
        assert!(
            spec.command_windows.is_none(),
            "claude 无 commandWindows 字段"
        );
        assert_eq!(spec.helper_path.as_deref(), Some(HELPER));
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "断言 Windows 形态（bash 包装/反斜杠分隔符语义）；非 Windows 平台行为另测"
    )]
    fn codex_windows_semantics_keeps_bash_command_and_sets_command_windows() {
        let spec = hook_command_spec_for_impl(
            "codex",
            std::path::Path::new(SCRIPT),
            Some(std::path::Path::new(HELPER)),
            true,
        );
        assert_eq!(
            spec.command, "bash C:/Users/u/.tuvis/hooks/status-hook.sh",
            "codex 的 command 恒为 bash 形态（非 Windows 落地用，行为不变）"
        );
        assert_eq!(
            spec.command_windows.as_deref(),
            Some("C:/Users/u/.tuvis/bin/tuvis-hook-listener.exe"),
            "Windows 走官方 commandWindows 直启 helper（cmd 包装下裸 bash 不可解析的根治）"
        );
        assert_eq!(spec.helper_path.as_deref(), Some(HELPER));
    }

    #[test]
    fn unix_semantics_keep_bash_form_without_windows_field() {
        // Claude 无 helper 时回退 bash；Codex 即使有 helper 也保持 bash。
        for (tool, helper) in [
            ("claude", None),
            ("codex", Some(std::path::Path::new(HELPER))),
        ] {
            let spec =
                hook_command_spec_for_impl(tool, std::path::Path::new(SCRIPT), helper, false);
            assert_eq!(
                spec.command,
                super::hook_command_for(std::path::Path::new(SCRIPT)),
                "unix 语义 = bash 兜底形态"
            );
            assert_eq!(spec.command_windows, None);
            assert_eq!(spec.helper_path, None);
        }
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "断言 Windows 形态（bash 包装/反斜杠分隔符语义）；非 Windows 平台行为另测"
    )]
    fn helper_absent_falls_back_to_bash_on_both_platforms() {
        // helper 未随包分发是合法状态：Windows 语义也必须回落 bash 形态（零回归）
        for (tool, win) in [
            ("claude", true),
            ("codex", true),
            ("claude", false),
            ("codex", false),
        ] {
            let spec = hook_command_spec_for_impl(tool, std::path::Path::new(SCRIPT), None, win);
            assert_eq!(spec.command, "bash C:/Users/u/.tuvis/hooks/status-hook.sh");
            assert_eq!(spec.command_windows, None);
            assert_eq!(spec.helper_path, None);
        }
    }

    #[test]
    fn kimi_semantics_direct_helper_without_windows_field() {
        // T2：kimi + helper → command 直启 helper（[[hooks]] 无 commandWindows
        // 字段，两平台同形）；helper 缺席 → 兜底 bash 形态（但生产侧 register_all_hooks
        // 对 kimi+helper 缺席直接跳过注册，兜底规格不会落盘——见 impl 注释）
        let spec = hook_command_spec_for_impl(
            "kimi",
            std::path::Path::new(SCRIPT),
            Some(std::path::Path::new(HELPER)),
            true,
        );
        assert_eq!(
            spec.command, "C:/Users/u/.tuvis/bin/tuvis-hook-listener.exe",
            "kimi 的 command 必须直启 helper"
        );
        assert_eq!(
            spec.command_windows, None,
            "kimi 官方 [[hooks]] 无 commandWindows 字段"
        );
        assert_eq!(spec.helper_path.as_deref(), Some(HELPER));
        // unix 语义同形（同一 command 落地）
        let unix = hook_command_spec_for_impl(
            "kimi",
            std::path::Path::new(SCRIPT),
            Some(std::path::Path::new(HELPER)),
            false,
        );
        assert_eq!(unix.command, spec.command);
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "断言 Windows 形态（bash 包装/反斜杠分隔符语义）；非 Windows 平台行为另测"
    )]
    fn other_tools_get_bash_fallback_even_with_helper() {
        // 未接 hook 通道的工具（opencode 等）：规格兜底 bash 形态（T2 起 kimi 已
        // 接入自有通道，不再是兜底成员）
        let spec = hook_command_spec_for_impl(
            "opencode",
            std::path::Path::new(SCRIPT),
            Some(std::path::Path::new(HELPER)),
            true,
        );
        assert_eq!(spec.command, "bash C:/Users/u/.tuvis/hooks/status-hook.sh");
        assert_eq!(spec.command_windows, None);
        assert_eq!(spec.helper_path, None);
    }
}

/// T1 存量迁移（register_hooks_in_file 判据扩展：脚本路径 + helper 路径双标记）
#[cfg(test)]
mod helper_migration_tests {
    use super::{register_hooks_in_file, HookCommandSpec};

    const SCRIPT: &str = r"C:\Users\u\.tuvis\hooks\status-hook.sh";
    const HELPER: &str = r"C:\Users\u\.tuvis\bin\tuvis-hook-listener.exe";
    const HELPER_CMD: &str = "C:/Users/u/.tuvis/bin/tuvis-hook-listener.exe";

    fn our_entry(cmd: &str) -> serde_json::Value {
        serde_json::json!({ "matcher": "", "hooks": [{ "type": "command", "command": cmd }] })
    }

    fn claude_spec() -> HookCommandSpec {
        HookCommandSpec {
            command: HELPER_CMD.to_string(),
            command_windows: None,
            helper_path: Some(HELPER.to_string()),
        }
    }

    fn codex_spec() -> HookCommandSpec {
        HookCommandSpec {
            command: "bash C:/Users/u/.tuvis/hooks/status-hook.sh".to_string(),
            command_windows: Some(HELPER_CMD.to_string()),
            helper_path: Some(HELPER.to_string()),
        }
    }

    /// claude 形态迁移：settings.json 旧 bash 条目（正斜杠历史形态）→ command
    /// 原地改写为 helper 直启命令；用户条目不受影响
    #[test]
    fn claude_bash_entry_migrates_to_helper_command() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("settings.json");
        std::fs::write(
            &cfg,
            serde_json::json!({"hooks": {"Stop": [
                our_entry("bash C:/Users/u/.tuvis/hooks/status-hook.sh"),
                { "matcher": "Bash", "hooks": [{ "type": "command", "command": "user-own" }] }
            ]}})
            .to_string(),
        )
        .unwrap();

        let (added, migrated) =
            register_hooks_in_file(&cfg, &["Stop"], true, SCRIPT, &claude_spec(), &[]).unwrap();
        assert_eq!((added, migrated), (0, 1), "应为纯迁移零新增");
        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let entry = &out["hooks"]["Stop"][0]["hooks"][0];
        assert_eq!(
            entry["command"], HELPER_CMD,
            "command 必须改写为 helper 直启"
        );
        assert!(
            entry.get("commandWindows").is_none(),
            "claude 条目不得带 commandWindows 字段"
        );
        assert_eq!(
            out["hooks"]["Stop"][1]["hooks"][0]["command"], "user-own",
            "用户条目必须原样保留"
        );
    }

    /// codex 形态迁移：hooks.json 旧 bash 条目 → command 保持 bash（非 Windows
    /// 落地用）+ 注入官方 commandWindows 字段指向 helper
    #[test]
    fn codex_bash_entry_gains_command_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("hooks.json");
        std::fs::write(
            &cfg,
            serde_json::json!({"hooks": {"Stop": [our_entry("bash C:/Users/u/.tuvis/hooks/status-hook.sh")]}})
                .to_string(),
        )
        .unwrap();

        let (added, migrated) =
            register_hooks_in_file(&cfg, &["Stop"], true, SCRIPT, &codex_spec(), &[]).unwrap();
        assert_eq!((added, migrated), (0, 1), "commandWindows 注入计入迁移");
        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let entry = &out["hooks"]["Stop"][0]["hooks"][0];
        assert_eq!(
            entry["command"], "bash C:/Users/u/.tuvis/hooks/status-hook.sh",
            "codex 的 command 保持 bash 形态（unix 行为不变）"
        );
        assert_eq!(entry["commandWindows"], HELPER_CMD);
    }

    /// codex 完全迁移后的稳定态：command + commandWindows 均与规格一致 → already
    /// 跳过、零改动（文件不重写，字节不变）
    #[test]
    fn codex_fully_migrated_entry_is_stable() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("hooks.json");
        let before = serde_json::json!({"hooks": {"Stop": [serde_json::json!({
            "matcher": "",
            "hooks": [{ "type": "command", "command": "bash C:/Users/u/.tuvis/hooks/status-hook.sh",
                        "commandWindows": HELPER_CMD }]
        })]}})
        .to_string();
        std::fs::write(&cfg, &before).unwrap();

        let (added, migrated) =
            register_hooks_in_file(&cfg, &["Stop"], true, SCRIPT, &codex_spec(), &[]).unwrap();
        assert_eq!((added, migrated), (0, 0), "稳定态零新增零迁移");
        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            before,
            "稳定态不得重写文件"
        );
    }

    /// helper 路径变更（升级换位置）等场景：旧 commandWindows 值原地刷新
    #[test]
    fn stale_command_windows_value_is_refreshed() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("hooks.json");
        std::fs::write(
            &cfg,
            serde_json::json!({"hooks": {"Stop": [our_entry("bash C:/Users/u/.tuvis/hooks/status-hook.sh")]}})
                .to_string(),
        )
        .unwrap();
        // 第一轮：注入 commandWindows
        register_hooks_in_file(&cfg, &["Stop"], true, SCRIPT, &codex_spec(), &[]).unwrap();
        // 第二轮（规格换新 helper 路径）：旧值必须被刷新，不产生双条目
        let new_spec = HookCommandSpec {
            command: "bash C:/Users/u/.tuvis/hooks/status-hook.sh".to_string(),
            command_windows: Some("C:/new/bin/tuvis-hook-listener.exe".to_string()),
            helper_path: Some(r"C:\new\bin\tuvis-hook-listener.exe".to_string()),
        };
        let (added, migrated) =
            register_hooks_in_file(&cfg, &["Stop"], true, SCRIPT, &new_spec, &[]).unwrap();
        assert_eq!((added, migrated), (0, 1));
        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let entries = out["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "不得追加双条目");
        assert_eq!(
            entries[0]["hooks"][0]["commandWindows"],
            "C:/new/bin/tuvis-hook-listener.exe"
        );
    }

    /// 非我方条目不动（helper 形态含脚本路径误写用户命令的边界也不误伤——判据
    /// 是「含标记」而非「等于标记」与 F3 语义一致，但用户命令不含任何标记）
    #[test]
    fn non_mam_entries_are_untouched_and_still_get_ours_appended() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("settings.json");
        std::fs::write(
            &cfg,
            serde_json::json!({"hooks": {"Stop": [
                { "matcher": "", "hooks": [{ "type": "command", "command": "my-own-listener" }] }
            ]}})
            .to_string(),
        )
        .unwrap();

        let (added, migrated) =
            register_hooks_in_file(&cfg, &["Stop"], true, SCRIPT, &claude_spec(), &[]).unwrap();
        assert_eq!((added, migrated), (1, 0), "仅追加我方条目");
        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let entries = out["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0]["hooks"][0]["command"], "my-own-listener",
            "用户条目不动"
        );
        assert_eq!(entries[1]["hooks"][0]["command"], HELPER_CMD);
    }

    /// 空配置冷注册：claude 规格直接落 helper 命令条目
    #[test]
    fn fresh_claude_registration_writes_helper_command() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("settings.json");
        let (added, migrated) =
            register_hooks_in_file(&cfg, &["Stop"], true, SCRIPT, &claude_spec(), &[]).unwrap();
        assert_eq!((added, migrated), (1, 0));
        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(out["hooks"]["Stop"][0]["hooks"][0]["command"], HELPER_CMD);
    }
}

/// T1 helper 安装管道（install_marker_helper 先例扩展的共用核心）
#[cfg(test)]
mod helper_install_tests {
    use super::{helper_install_dir, install_helper_from_to, probe_helper_from_to};

    #[test]
    fn install_dir_is_home_mam_bin() {
        let home = std::path::Path::new("/home/u");
        assert_eq!(
            helper_install_dir(home),
            std::path::Path::new("/home/u").join(".tuvis").join("bin")
        );
    }

    #[test]
    fn listener_first_install_and_update_prefer_native_name() {
        let home = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let dst = super::helper_install_dir(home.path());
        let native = format!("tuvis-hook-listener{}", std::env::consts::EXE_SUFFIX);
        let expected = dst.join(&native);
        assert_eq!(super::antigravity_hook_listener_path(home.path()), expected);
        let names = &super::HOOK_LISTENER_HELPER_NAMES;
        std::fs::write(src.path().join(names[1]), b"other").unwrap();
        for version in [b"v1", b"v2"] {
            std::fs::write(src.path().join(&native), version).unwrap();
            assert_eq!(
                install_helper_from_to(src.path(), &dst, names).unwrap(),
                expected
            );
            assert_eq!(std::fs::read(&expected).unwrap(), version);
            assert_eq!(super::antigravity_hook_listener_path(home.path()), expected);
        }
    }

    #[test]
    fn copies_first_existing_candidate_with_dotted_names() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        // 两个候选都在：Windows 发行 .exe 序在前（与 tuvis-marker 候选序一致）
        std::fs::write(src.path().join("tuvis-hook-listener.exe"), b"exe").unwrap();
        std::fs::write(src.path().join("tuvis-hook-listener"), b"bare").unwrap();
        let names = ["tuvis-hook-listener.exe", "tuvis-hook-listener"];
        let installed =
            install_helper_from_to(src.path(), dst.path(), &names).expect("候选在场必须安装成功");
        assert_eq!(
            installed,
            dst.path().join("tuvis-hook-listener.exe"),
            "按候选序取首个存在者"
        );
        assert_eq!(
            std::fs::read(dst.path().join("tuvis-hook-listener.exe")).unwrap(),
            b"exe"
        );
        // 2026-12-06 B2.2 发包链回归锁：helper 落盘必须带可执行位，否则 hook
        // 直启会 EACCES（externalBin 随包的 helper 依赖本安装管道补 0755）
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&installed).unwrap().permissions().mode();
            assert_ne!(
                mode & 0o111,
                0,
                "安装后的 helper 必须可执行（实际 mode={mode:o}）"
            );
        }
    }

    /// **已有安装副本回退**（2026-10-03 事故修复回归锁）：源目录无候选 + dst 已有
    /// 先前安装的副本 → 返回该副本（而非 None → bash 规格回落改写 settings）。
    /// 还原动作（变异）：删掉 dst 回退循环 → 返回 None、本用例先红。
    #[test]
    fn falls_back_to_existing_installed_copy_when_src_absent() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        // src 空（无 feature 构建形态）；dst 有先前安装的副本
        std::fs::write(dst.path().join("tuvis-hook-listener.exe"), b"installed").unwrap();
        let names = ["tuvis-hook-listener.exe", "tuvis-hook-listener"];
        let installed = install_helper_from_to(src.path(), dst.path(), &names)
            .expect("dst 已有副本必须回退成功");
        assert_eq!(
            installed,
            dst.path().join("tuvis-hook-listener.exe"),
            "回退到已有安装副本"
        );
        assert_eq!(
            std::fs::read(dst.path().join("tuvis-hook-listener.exe")).unwrap(),
            b"installed",
            "回退不覆盖既有副本"
        );
    }

    #[test]
    fn falls_back_to_bare_name_when_exe_absent() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let src_bin = src.path().join("tuvis-hook-listener");
        std::fs::write(&src_bin, b"bare").unwrap();
        // 发行包内文件可能不带可执行位（拷贝/解包保留 0644）：安装侧必须补 0755
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&src_bin, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let names = ["tuvis-hook-listener.exe", "tuvis-hook-listener"];
        let installed = install_helper_from_to(src.path(), dst.path(), &names)
            .expect("裸名候选在场必须安装成功");
        assert_eq!(installed, dst.path().join("tuvis-hook-listener"));
        assert_eq!(
            std::fs::read(&installed).unwrap(),
            b"bare",
            "安装必须是逐字节拷贝，不得改写内容"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&installed).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o777,
                0o755,
                "裸名落盘必须 0755（源 0644，实际 mode={mode:o}）"
            );
        }
    }

    #[test]
    fn missing_candidates_yield_none_and_dst_dir_created() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let target = dst.path().join("bin");
        assert!(
            install_helper_from_to(src.path(), &target, &["tuvis-hook-listener.exe"]).is_none(),
            "候选全缺 → None（注册回落 bash 形态的合法状态）"
        );
        assert!(target.is_dir(), "目标目录仍应创建（幂等分发语义）");
    }

    #[test]
    fn overwrite_keeps_installed_helper_fresh() {
        // 升级覆盖语义：无条件重拷保证新版 helper 生效（tuvis-marker 先例）
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let names = ["tuvis-hook-listener.exe"];
        std::fs::write(src.path().join("tuvis-hook-listener.exe"), b"v1").unwrap();
        install_helper_from_to(src.path(), dst.path(), &names).unwrap();
        std::fs::write(src.path().join("tuvis-hook-listener.exe"), b"v2").unwrap();
        install_helper_from_to(src.path(), dst.path(), &names).unwrap();
        assert_eq!(
            std::fs::read(dst.path().join("tuvis-hook-listener.exe")).unwrap(),
            b"v2",
            "重装必须覆盖旧版"
        );
    }

    /// 1A probe 探测（纯读零写）：src 有 .exe 候选 → Some(src)，且 dst 侧零足迹
    ///（不拷贝、不建目录——probe 与 install 的副作用分界线）
    #[test]
    fn probe_finds_src_exe_candidate_without_side_effects() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("tuvis-hook-listener.exe"), b"exe").unwrap();
        let names = ["tuvis-hook-listener.exe", "tuvis-hook-listener"];
        assert_eq!(
            probe_helper_from_to(src.path(), dst.path(), &names),
            Some(src.path().join("tuvis-hook-listener.exe"))
        );
        assert!(
            !dst.path().join("tuvis-hook-listener.exe").exists(),
            "probe 不得拷贝文件"
        );
    }

    /// 1A probe：两处皆无 → None，且 dst 目录不被创建——探针必须在「从未安装过」
    /// 的机器上零足迹（install 会 create_dir_all，这正是本探针的存在意义：设置页
    /// 打开信号健康度分区不应在用户磁盘上留下任何东西）
    #[test]
    fn probe_absent_everywhere_yields_none_without_creating_dst() {
        let src = tempfile::tempdir().unwrap();
        let dst_parent = tempfile::tempdir().unwrap();
        let dst = dst_parent.path().join("bin"); // 刻意不存在的深层目录
        assert!(
            probe_helper_from_to(src.path(), &dst, &["tuvis-hook-listener.exe"]).is_none(),
            "两处皆无 → None"
        );
        assert!(!dst.exists(), "probe 不得创建目录（无副作用纪律）");
    }

    /// 1A probe：src 无候选 + dst 有历史副本 → Some(dst)——2026-10-03 回退语义的
    /// probe 侧镜像（老安装的副本让 helper 仍算「在场」，不误报未分发）
    #[test]
    fn probe_falls_back_to_installed_copy() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(dst.path().join("tuvis-hook-listener.exe"), b"installed").unwrap();
        let names = ["tuvis-hook-listener.exe", "tuvis-hook-listener"];
        assert_eq!(
            probe_helper_from_to(src.path(), dst.path(), &names),
            Some(dst.path().join("tuvis-hook-listener.exe"))
        );
    }

    /// install / probe 存在性同源回归锁（1A 关键纪律）：同一布局下两者 Some/None
    /// 结论必须一致——将来任一侧改判定（加候选名/改回退语义）忘了另一侧时本用例
    /// 先红。probe 先跑（干净状态），install 后跑（含拷贝副作用不影响同布局判定）
    #[test]
    fn probe_agrees_with_install_presence_across_layouts() {
        let names = ["tuvis-hook-listener.exe", "tuvis-hook-listener"];
        for (layout, expected_present) in [
            ("both-absent", false),
            ("src-exe", true),
            ("src-bare", true),
            ("dst-copy-only", true),
        ] {
            let src = tempfile::tempdir().unwrap();
            let dst = tempfile::tempdir().unwrap();
            match layout {
                "src-exe" => {
                    std::fs::write(src.path().join("tuvis-hook-listener.exe"), b"e").unwrap();
                }
                "src-bare" => {
                    std::fs::write(src.path().join("tuvis-hook-listener"), b"b").unwrap();
                }
                "dst-copy-only" => {
                    std::fs::write(dst.path().join("tuvis-hook-listener"), b"old").unwrap();
                }
                _ => {}
            }
            assert_eq!(
                probe_helper_from_to(src.path(), dst.path(), &names).is_some(),
                expected_present,
                "probe 布局 {layout} 判定错误"
            );
            assert_eq!(
                install_helper_from_to(src.path(), dst.path(), &names).is_some(),
                expected_present,
                "install 布局 {layout} 判定错误（与 probe 漂移）"
            );
        }
    }
}

/// T1 事件格式 round-trip：helper 产出的事件文件必须被读取侧原样认得
#[cfg(test)]
mod helper_event_roundtrip_tests {
    use super::read_hook_events_from;
    use crate::monitor::hook_listener::{event_body, now_unix, parse_hook_stdin, write_event_file};

    /// 写侧（helper 内核）→ 读侧（read_hook_events_from）全链：文件名键 / event /
    /// ts / last_event_at 逐字段一致；同会话覆盖写后读到最新
    #[test]
    fn helper_event_file_roundtrips_through_reader() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_payload = r#"{"session_id":"01a08083-5ca0-4948-8276-9a0b8c7d6e5f",
            "hook_event_name":"Stop","cwd":"E:\\proj","transcript_path":"/x.jsonl"}"#;
        let parsed = parse_hook_stdin(claude_payload).expect("claude 样本必须可解析");

        let ts1 = now_unix();
        write_event_file(tmp.path(), &parsed, ts1).unwrap();
        let m = read_hook_events_from(tmp.path());
        assert_eq!(m.len(), 1, "单会话单卡");
        let ev = m
            .get("01a08083-5ca0-4948-8276-9a0b8c7d6e5f")
            .expect("文件名即键");
        assert_eq!(ev.event, "Stop");
        assert_eq!(ev.ts, ts1);
        assert_eq!(
            ev.last_event_at,
            event_body(&parsed, ts1)
                .split_once("\"last_event_at\":\"")
                .and_then(|(_, rest)| rest.split('"').next())
                .unwrap_or_default(),
            "last_event_at 与写侧同源"
        );

        // 覆盖写（同会话新事件）→ 读取侧拿到最新 ts（保留最新状态语义）
        let ts2 = ts1 + 2;
        write_event_file(tmp.path(), &parsed, ts2).unwrap();
        let m = read_hook_events_from(tmp.path());
        assert_eq!(m["01a08083-5ca0-4948-8276-9a0b8c7d6e5f"].ts, ts2);
    }

    /// 白名单/临时文件边界：helper 不会为非法 sid 落盘；原子写中间态（*.tmp）
    /// 永不入读取侧键集
    #[test]
    fn reader_skips_helper_tmp_files_and_illegal_names() {
        let tmp = tempfile::tempdir().unwrap();
        let ts = now_unix();
        let body = format!(
            r#"{{"event":"Stop","session_id":"sid-ok","cwd":"","ts":{ts},"last_event_at":"2026-09-20T00:00:00Z"}}"#
        );
        std::fs::write(tmp.path().join("sid-ok.json"), &body).unwrap();
        // helper 原子写中间态形态（<sid>.<pid>.tmp）
        std::fs::write(tmp.path().join("sid-ok.424242.tmp"), &body).unwrap();
        // 非法 sid 文件（路径注入形态）
        std::fs::write(tmp.path().join("bad.name.json"), &body).unwrap();

        let m = read_hook_events_from(tmp.path());
        assert_eq!(m.len(), 1, "只认白名单 sid 的 .json: {:?}", m.keys());
        assert!(m.contains_key("sid-ok"));
    }
}

/// B4 收口：clear spool 消费（保留 Clear 事件，同间隔 clear→mark 按序）
#[cfg(test)]
mod clear_spool_consumption_tests {
    use super::{
        consume_clear_events_from, delete_clear_spool_files, has_pending_clear_for,
        read_clear_spool_groups, read_hook_events_from,
    };
    use crate::monitor::hook_listener::{event_body, parse_hook_stdin, write_event_file};

    fn write_spool(dir: &std::path::Path, sid: &str, event: &str, ts: i64) {
        let parsed = parse_hook_stdin(&format!(
            r#"{{"session_id":"{sid}","hook_event_name":"{event}"}}"#
        ))
        .unwrap();
        write_event_file(dir, &parsed, ts).unwrap();
    }

    /// 同间隔 Clear+Mark → spool 清事件被消费并按 ts 升序返回，Main 事件文件仍是
    /// Mark（读取侧读到最新）。消费后 spool 删除（二次消费为空）。
    #[test]
    fn clear_spool_consumed_in_order_and_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // 用当前时间（spool 与事件文件共用 30s TTL，固定远古 ts 会被 TTL 丢弃）
        let now = chrono::Utc::now().timestamp();
        write_spool(dir, "s-b4", "PostToolUse", now - 2); // Clear（旧问卷答完）
        write_spool(dir, "s-b4", "Stop", now - 1); // 另一 Clear（更晚）
                                                   // 主事件文件被同内容新问卷 Mark 覆盖（helper 不会为 Mark 落 spool）
        let mark = parse_hook_stdin(
            r#"{"session_id":"s-b4","hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"q","header":"h","options":[{"label":"a","description":"d"}],"multiSelect":false}]}}"#,
        )
        .unwrap();
        write_event_file(dir, &mark, now).unwrap();

        let clears = consume_clear_events_from(dir);
        let v = clears.get("s-b4").expect("清事件被消费");
        assert_eq!(v.len(), 2, "两个 Clear 都保留（不被 Mark 覆盖丢掉）");
        assert_eq!(v[0].event, "PostToolUse");
        assert_eq!(v[1].event, "Stop", "按 ts 升序（clear→按序）");
        assert_eq!(v[0].ts, now - 2);
        assert_eq!(v[1].ts, now - 1);

        // 主事件文件仍读到 Mark（问答进入），与 spool 各司其职
        let m = read_hook_events_from(dir);
        assert_eq!(m["s-b4"].event, "PreToolUse");
        assert_eq!(m["s-b4"].ts, now);

        // 消费后 spool 删除（二次消费为空）
        let again = consume_clear_events_from(dir);
        assert!(again.is_empty(), "消费一次即销账，不重复清");
    }

    /// TTL：超 30s 的 spool 被直接删除且不返回（不无限增长）
    #[test]
    fn clear_spool_ttl_expires_and_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = chrono::Utc::now().timestamp();
        write_spool(dir, "s-ttl", "Stop", now - 31); // 超龄
        write_spool(dir, "s-ttl", "Stop", now); // 新鲜
        let clears = consume_clear_events_from(dir);
        let v = clears.get("s-ttl").expect("新鲜 spool 返回");
        assert_eq!(v.len(), 1, "超龄 spool 被丢弃，只留新鲜的");
        // 超龄文件已删（目录里只剩主事件文件，spool 消费后也删）
        let spools: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("clear"))
            .collect();
        assert!(spools.is_empty(), "TTL 超龄 + 已消费 spool 均被删除");
    }

    /// 单会话上限：同会话高频 Clear 超过上限只保留**最新** N 条。
    /// 用不同时间戳（取未来秒，仍落在 TTL 窗内）证明保留的是最新而非任意 N 条。
    #[test]
    fn clear_spool_per_session_cap_keeps_newest_by_timestamp() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = chrono::Utc::now().timestamp();
        let n = crate::monitor::hook_listener::CLEAR_SPOOL_MAX_PER_SESSION + 10;
        // ts 递增（未来秒：now - ts < 0 < 30，全部视为新鲜）
        for i in 0..n {
            write_spool(dir, "s-cap", "Stop", now + i as i64);
        }
        let clears = consume_clear_events_from(dir);
        let v = clears.get("s-cap").expect("spool 被消费");
        assert_eq!(
            v.len(),
            crate::monitor::hook_listener::CLEAR_SPOOL_MAX_PER_SESSION,
            "超上限只保留最新 N 条"
        );
        // 保留的必须是 ts 最大的 N 条（最后一条 = 最大 ts）
        let first_kept =
            now + (n - crate::monitor::hook_listener::CLEAR_SPOOL_MAX_PER_SESSION) as i64;
        assert_eq!(v.first().map(|e| e.ts), Some(first_kept), "裁掉的是更旧的");
        assert_eq!(v.last().map(|e| e.ts), Some(now + n as i64 - 1));
        assert!(
            v.windows(2).all(|w| w[0].ts < w[1].ts),
            "返回序列按 ts 升序"
        );
    }

    /// 伪造防御：正文 session_id 与文件名 sid 不符的 spool 不被消费（错配跳过）
    #[test]
    fn clear_spool_rejects_sid_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = chrono::Utc::now().timestamp();
        // 文件名 sid = s-fake，正文 session_id = s-other
        let parsed =
            parse_hook_stdin(r#"{"session_id":"s-other","hook_event_name":"Stop"}"#).unwrap();
        let body = event_body(&parsed, now);
        let fname = format!("s-fake.clear.{now}.1.0.json");
        std::fs::write(dir.join(&fname), body).unwrap();
        let clears = consume_clear_events_from(dir);
        assert!(clears.is_empty(), "错配 spool 不被消费");
    }

    fn spool_names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// hook 目录精确断言：Clear+Mark 后目录只应有主事件文件 + 两个 clear spool，
    /// 不得残留任何 `*.tmp`（helper 原子写中间态）。
    #[test]
    fn clear_and_mark_directory_has_exactly_main_file_and_spools() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = chrono::Utc::now().timestamp();
        write_spool(dir, "s-exact", "PostToolUse", now - 2);
        write_spool(dir, "s-exact", "Stop", now - 1);
        let mark = parse_hook_stdin(
            r#"{"session_id":"s-exact","hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"q","header":"h","options":[{"label":"a"}]}]}}"#,
        )
        .unwrap();
        write_event_file(dir, &mark, now).unwrap();

        let names = spool_names(dir);
        assert_eq!(
            names
                .iter()
                .filter(|n| n.as_str() == "s-exact.json")
                .count(),
            1,
            "主事件文件恰一个: {names:?}"
        );
        assert_eq!(
            names
                .iter()
                .filter(|n| n.starts_with("s-exact.clear.") && n.ends_with(".json"))
                .count(),
            2,
            "两个 Clear 各一 spool: {names:?}"
        );
        assert_eq!(names.len(), 3, "目录只允许主文件+两 spool: {names:?}");
        assert!(
            !names.iter().any(|n| n.ends_with(".tmp")),
            "不得残留临时文件: {names:?}"
        );
    }

    /// 全局上限：跨 SID 超量时只返回最新 N 组，**旧组文件留在磁盘**（不静默删除
    /// 最后失效证据），下一轮扫描仍可继续处理。
    #[test]
    fn clear_spool_global_cap_keeps_newest_groups_without_deleting_evidence() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = chrono::Utc::now().timestamp();
        let cap = crate::monitor::hook_listener::CLEAR_SPOOL_MAX_TOTAL;
        let total = cap + 3;
        for i in 0..total {
            let sid = format!("s-global-{i:04}");
            write_spool(dir, &sid, "Stop", now + i as i64);
        }
        let groups = read_clear_spool_groups(dir);
        assert_eq!(groups.len(), cap, "本次只处理最新 {cap} 组");
        assert!(
            groups.iter().all(|g| g.session_id != "s-global-0000"),
            "最旧组不得进入本轮处理"
        );
        // 最旧组的文件必须还在（不删除失效证据）
        assert!(
            std::fs::read_dir(dir).unwrap().flatten().any(|e| e
                .file_name()
                .to_string_lossy()
                .starts_with("s-global-0000.clear.")),
            "超全局上限的旧 spool 必须保留"
        );
        // 最新组必须在返回集
        assert!(groups
            .iter()
            .any(|g| g.session_id == format!("s-global-{:04}", total - 1)));
    }

    /// 同秒多条 Clear：按文件名字典序（helper pid+seq 单调）稳定排序，且同 SID
    /// 只保留最后一条作为 `latest`。
    #[test]
    fn clear_spool_same_second_order_is_filename_deterministic() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = chrono::Utc::now().timestamp();
        // 手写同名秒不同 seq 的 spool（write_event_file 内部 seq 单调，但显式构造
        // 可把「同秒」边界钉死）
        let body = |event: &str| {
            event_body(
                &parse_hook_stdin(&format!(
                    r#"{{"session_id":"s-same","hook_event_name":"{event}"}}"#
                ))
                .unwrap(),
                now,
            )
        };
        for (seq, event) in ["Stop", "PostToolUse", "Interrupt"].iter().enumerate() {
            let fname = format!("s-same.clear.{now}.1.{seq}.json");
            std::fs::write(dir.join(fname), body(event)).unwrap();
        }
        let groups = read_clear_spool_groups(dir);
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        let names: Vec<&str> = g
            .events
            .iter()
            .map(|e| e.event.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["Stop", "PostToolUse", "Interrupt"],
            "按文件名 seq 升序"
        );
        assert_eq!(g.latest.event, "Interrupt", "latest = 文件名序最后一条");
        assert!(!g.expired);
    }

    #[test]
    fn pending_clear_is_conservative_when_matching_spool_is_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("s-unreadable.clear.100.1.1.json"),
            "invalid json",
        )
        .unwrap();
        assert!(has_pending_clear_for(tmp.path(), "s-unreadable"));
        assert!(!has_pending_clear_for(tmp.path(), "s-other"));
    }

    /// 非消费式读取：连续读取两次文件仍在；`has_pending_clear_for` 只看该 SID
    /// 且不删文件（含超 TTL 的残留证据）。
    #[test]
    fn clear_spool_read_is_non_consuming_and_pending_check_is_strict() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = chrono::Utc::now().timestamp();
        write_spool(dir, "s-pending", "Stop", now - 31); // 超 TTL 但从未消费
        write_spool(dir, "s-other", "Stop", now);
        assert!(has_pending_clear_for(dir, "s-pending"), "超龄残留仍是证据");
        assert!(has_pending_clear_for(dir, "s-other"));
        assert!(!has_pending_clear_for(dir, "s-absent"));
        let first = read_clear_spool_groups(dir);
        let second = read_clear_spool_groups(dir);
        assert_eq!(first.len(), 2);
        assert_eq!(second.len(), 2);
        assert_eq!(
            spool_names(dir)
                .iter()
                .filter(|n| n.contains(".clear."))
                .count(),
            2,
            "读取不得删除文件"
        );
        let expired = first.iter().find(|g| g.session_id == "s-pending").unwrap();
        assert!(expired.expired && expired.events.is_empty());
        assert_eq!(expired.latest.event, "Stop");
        // 显式删除后才消失
        delete_clear_spool_files(&expired.files);
        assert!(!has_pending_clear_for(dir, "s-pending"));
    }
}

/// T2 审批事件注册扩展（批次甲，issue #74）：三家注册形态快照 + codex 新事件
/// 存量迁移扩展 + kimi TOML 注册 round-trip。全部 tempdir 缝，零接触真实 ~/.tuvis
#[cfg(test)]
mod t2_approval_registration_tests {
    use super::{
        hooks_toml_verified, register_hooks_in_file, register_kimi_hooks_in_file, HookCommandSpec,
    };
    use crate::adapter::AgentAdapter;
    use crate::adapter::{claude::ClaudeAdapter, codex::CodexAdapter, kimi::KimiAdapter};

    const SCRIPT: &str = r"C:\Users\u\.tuvis\hooks\status-hook.sh";
    const HELPER: &str = r"C:\Users\u\.tuvis\bin\tuvis-hook-listener.exe";
    const HELPER_CMD: &str = "C:/Users/u/.tuvis/bin/tuvis-hook-listener.exe";
    const BASH_CMD: &str = "bash C:/Users/u/.tuvis/hooks/status-hook.sh";

    fn claude_spec() -> HookCommandSpec {
        HookCommandSpec {
            command: HELPER_CMD.to_string(),
            command_windows: None,
            helper_path: Some(HELPER.to_string()),
        }
    }

    fn codex_spec() -> HookCommandSpec {
        HookCommandSpec {
            command: BASH_CMD.to_string(),
            command_windows: Some(HELPER_CMD.to_string()),
            helper_path: Some(HELPER.to_string()),
        }
    }

    fn kimi_spec() -> HookCommandSpec {
        HookCommandSpec {
            command: HELPER_CMD.to_string(),
            command_windows: None,
            helper_path: Some(HELPER.to_string()),
        }
    }

    /// 生产同款 matcher 注册面（register_all_hooks 的 filter_map 同构）
    fn adapter_matchers(
        adapter: &dyn AgentAdapter,
        events: &[&'static str],
    ) -> Vec<(&'static str, &'static str)> {
        events
            .iter()
            .filter_map(|e| adapter.hook_event_matcher(e).map(|m| (*e, m)))
            .collect()
    }

    // ---------- 事件清单快照（三家） ----------

    #[test]
    fn hook_event_lists_snapshot() {
        // claude：六既有事件 + T2 三事件（PostToolUseFailure 清除链补齐 /
        // PermissionRequest 即时信号 / Notification 晚 6s 文本信号）
        assert_eq!(
            ClaudeAdapter.hook_events(),
            vec![
                "Stop",
                "UserPromptSubmit",
                "SessionStart",
                "SessionEnd",
                "PreToolUse",
                "PostToolUse",
                "PostToolUseFailure",
                "PermissionRequest",
                "Notification",
            ]
        );
        // codex：六既有事件 + T2 双事件（PermissionRequest / Interrupt）
        assert_eq!(
            CodexAdapter.hook_events(),
            vec![
                "Stop",
                "UserPromptSubmit",
                "SessionStart",
                "SessionEnd",
                "PreToolUse",
                "PostToolUse",
                "PermissionRequest",
                "Interrupt",
            ]
        );
        // kimi：T2 新接入（审批进入 + 审批完成）
        assert_eq!(
            KimiAdapter.hook_events(),
            vec!["PermissionRequest", "PermissionResult"]
        );
        // 三家键形态全 PascalCase（kimi/codex 由 F3/T2 定案）
        for a in [
            ClaudeAdapter.hook_event_case(),
            CodexAdapter.hook_event_case(),
            KimiAdapter.hook_event_case(),
        ] {
            assert_eq!(a, crate::adapter::HookEventCase::PascalCase);
        }
    }

    #[test]
    fn matcher_surface_is_claude_notification_only() {
        let events = ClaudeAdapter.hook_events();
        for e in &events {
            let want = if *e == "Notification" {
                Some("permission_prompt")
            } else {
                None
            };
            assert_eq!(ClaudeAdapter.hook_event_matcher(e), want, "claude {e}");
        }
        for e in CodexAdapter.hook_events() {
            assert_eq!(CodexAdapter.hook_event_matcher(e), None, "codex {e}");
        }
        for e in KimiAdapter.hook_events() {
            assert_eq!(KimiAdapter.hook_event_matcher(e), None, "kimi {e}");
        }
    }

    // ---------- claude 注册 JSON 快照（逐字段） ----------

    #[test]
    fn claude_registration_snapshot_fields() {
        let events = ClaudeAdapter.hook_events();
        let matchers = adapter_matchers(&ClaudeAdapter, &events);
        assert_eq!(matchers, vec![("Notification", "permission_prompt")]);

        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("settings.json");
        register_hooks_in_file(&cfg, &events, true, SCRIPT, &claude_spec(), &matchers).unwrap();

        let raw = std::fs::read_to_string(&cfg).unwrap();
        // 红线 3：注册形态零 async（codex 跳过 async 钩子；claude 同样不需要）
        assert!(!raw.contains("async"), "注册 JSON 不得出现 async: {raw}");
        assert!(
            !raw.contains("commandWindows"),
            "claude 官方无 commandWindows 字段"
        );
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let hooks = v["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), events.len(), "每事件恰一我方条目组");
        for e in &events {
            let entry = &hooks[*e][0];
            let want_matcher = if *e == "Notification" {
                "permission_prompt"
            } else {
                ""
            };
            assert_eq!(entry["matcher"], want_matcher, "{e} 的 matcher");
            let h = &entry["hooks"][0];
            assert_eq!(h["type"], "command");
            assert_eq!(h["command"], HELPER_CMD, "{e} 直启 helper");
            assert!(h.get("commandWindows").is_none(), "{e} 无 Windows 覆盖");
            assert!(h.get("async").is_none(), "{e} 无 async 字段");
        }
        // Notification 的 matcher 注册形态与官方同构：事件键 → [{matcher, hooks}]
        assert_eq!(hooks["Notification"][0]["matcher"], "permission_prompt");
    }

    // ---------- codex 注册 JSON 快照（逐字段） ----------

    #[test]
    fn codex_registration_snapshot_fields() {
        let events = CodexAdapter.hook_events();
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("hooks.json");
        register_hooks_in_file(&cfg, &events, true, SCRIPT, &codex_spec(), &[]).unwrap();

        let raw = std::fs::read_to_string(&cfg).unwrap();
        // 红线 3：零 async（T1 已满足，注册键扩展后必须仍然成立）
        assert!(!raw.contains("async"), "注册 JSON 不得出现 async: {raw}");
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let hooks = v["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), events.len());
        for e in &events {
            let entry = &hooks[*e][0];
            assert_eq!(entry["matcher"], "", "codex 审批事件无需 matcher");
            let h = &entry["hooks"][0];
            assert_eq!(h["type"], "command");
            // codex 形态：command 恒 bash（非 Windows 落地）+ commandWindows 直启
            assert_eq!(h["command"], BASH_CMD);
            assert_eq!(h["commandWindows"], HELPER_CMD);
            assert!(h.get("async").is_none());
        }
        // T2 双事件确在场（PascalCase 键）
        assert!(hooks.contains_key("PermissionRequest"));
        assert!(hooks.contains_key("Interrupt"));
    }

    // ---------- codex 新增事件的存量 camelCase 键迁移（T2 扩迁移用例） ----------

    #[test]
    fn codex_new_events_legacy_camel_keys_migrate() {
        // 存量文件：T2 新事件的旧 camelCase 键（permissionRequest/interrupt，形如
        // F3 前 camelCase 注册期的产物）+ 我方 bash 条目 → 注册后必须改键为
        // PascalCase 且旧键清除；我方标记集同时认得旧条目（迁移）与新条目（跳过）
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("hooks.json");
        let legacy = serde_json::json!({"hooks": {
            "permissionRequest": [serde_json::json!({
                "matcher": "", "hooks": [{"type": "command", "command": BASH_CMD}]
            })],
            "interrupt": [serde_json::json!({
                "matcher": "", "hooks": [{"type": "command", "command": BASH_CMD}]
            })],
        }});
        std::fs::write(&cfg, legacy.to_string()).unwrap();

        let (added, migrated) = register_hooks_in_file(
            &cfg,
            &["PermissionRequest", "Interrupt"],
            true,
            SCRIPT,
            &codex_spec(),
            &[],
        )
        .unwrap();
        assert_eq!(
            (added, migrated),
            (2, 2),
            "纯存量迁移：旧 camelCase 键清除 2 处（计入迁移）+ 新 PascalCase 键追加 2 条——跨键移除不参与 skip 守卫（复评 P1-1 语义），迁移经「删旧键+建新键」两步完成"
        );

        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let hooks = out["hooks"].as_object().unwrap();
        assert!(hooks.contains_key("PermissionRequest"), "{hooks:?}");
        assert!(hooks.contains_key("Interrupt"), "{hooks:?}");
        assert!(!hooks.contains_key("permissionRequest"));
        assert!(!hooks.contains_key("interrupt"));
        assert_eq!(
            hooks["PermissionRequest"][0]["hooks"][0]["commandWindows"], HELPER_CMD,
            "迁移顺带补齐 commandWindows（T1 形态）"
        );
        // 迁移后再注册 → 稳定态（零新增零迁移）
        let (added2, migrated2) = register_hooks_in_file(
            &cfg,
            &["PermissionRequest", "Interrupt"],
            true,
            SCRIPT,
            &codex_spec(),
            &[],
        )
        .unwrap();
        assert_eq!((added2, migrated2), (0, 0));
    }

    // ---------- kimi TOML 注册 round-trip ----------

    #[test]
    fn kimi_toml_registration_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        // 前置：用户已有 config.toml（顶层键 + 自有 [[hooks]] 条目）——保注释保
        // 格式编辑下必须原样保留
        std::fs::write(
            &cfg,
            "model = \"k2\"\n# 用户注释\n\n[[hooks]]\nevent = \"Stop\"\ncommand = \"user-own.sh\"\n",
        )
        .unwrap();

        let events = KimiAdapter.hook_events();
        let (added, migrated) =
            register_kimi_hooks_in_file(&cfg, &events, SCRIPT, &kimi_spec()).unwrap();
        assert_eq!((added, migrated), (2, 0), "两审批事件全新增");

        // round-trip：toml crate 独立解析（非写侧 toml_edit 自证）
        let raw = std::fs::read_to_string(&cfg).unwrap();
        assert!(!raw.contains("async"), "TOML 注册形态零 async: {raw}");
        let parsed: toml::Value = toml::from_str(&raw).unwrap();
        let hooks = parsed["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 3, "用户条目 + 两我方条目");
        assert_eq!(
            hooks[0]["event"].as_str(),
            Some("Stop"),
            "用户条目在前且原样保留"
        );
        assert_eq!(hooks[0]["command"].as_str(), Some("user-own.sh"));
        for (i, e) in events.iter().enumerate() {
            assert_eq!(hooks[i + 1]["event"].as_str(), Some(*e));
            assert_eq!(hooks[i + 1]["command"].as_str(), Some(HELPER_CMD));
            assert!(hooks[i + 1].get("matcher").is_none(), "不写多余字段");
        }
        assert_eq!(parsed["model"].as_str(), Some("k2"), "顶层键保留");
        assert!(raw.contains("# 用户注释"), "注释保留（toml_edit 语义）");

        // 核验判据：全事件在场 → 通过
        assert!(hooks_toml_verified(&raw, HELPER_CMD, &events));
        // 幂等：再注册零新增零迁移、字节不变
        let before = std::fs::read_to_string(&cfg).unwrap();
        let (added2, migrated2) =
            register_kimi_hooks_in_file(&cfg, &events, SCRIPT, &kimi_spec()).unwrap();
        assert_eq!((added2, migrated2), (0, 0));
        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            before,
            "稳定态不重写"
        );
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "断言 Windows 形态（bash 包装/反斜杠分隔符语义）；非 Windows 平台行为另测"
    )]
    fn kimi_stale_helper_command_is_refreshed_in_place() {
        // helper 换位升级：旧 command 原地刷新、不追加双条目
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        std::fs::write(&cfg, "").unwrap();
        let events = KimiAdapter.hook_events();
        register_kimi_hooks_in_file(&cfg, &events, SCRIPT, &kimi_spec()).unwrap();

        let new_spec = HookCommandSpec {
            command: "C:/new/bin/tuvis-hook-listener.exe".to_string(),
            command_windows: None,
            helper_path: Some(r"C:\new\bin\tuvis-hook-listener.exe".to_string()),
        };
        let (added, migrated) =
            register_kimi_hooks_in_file(&cfg, &events, SCRIPT, &new_spec).unwrap();
        assert_eq!((added, migrated), (0, 2), "两处 command 刷新计入迁移");
        let parsed: toml::Value = toml::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let hooks = parsed["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 2, "不得追加双条目");
        for h in hooks {
            assert_eq!(
                h["command"].as_str(),
                Some("C:/new/bin/tuvis-hook-listener.exe")
            );
        }
    }

    #[test]
    fn kimi_toml_verified_gates() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        std::fs::write(&cfg, "").unwrap();
        let events = KimiAdapter.hook_events();
        register_kimi_hooks_in_file(&cfg, &events, SCRIPT, &kimi_spec()).unwrap();
        let raw = std::fs::read_to_string(&cfg).unwrap();

        assert!(hooks_toml_verified(&raw, HELPER_CMD, &events));
        // command 漂移（旧 helper 路径）→ 不核验（注册修复入口可达）
        assert!(!hooks_toml_verified(
            &raw,
            "C:/old/bin/tuvis-hook-listener.exe",
            &events
        ));
        // 未注册事件 → 不核验
        assert!(!hooks_toml_verified(
            &raw,
            HELPER_CMD,
            &["UserPromptSubmit"]
        ));
        // 非 TOML 垃圾 → 不核验（不 panic）
        assert!(!hooks_toml_verified(
            "not [ valid toml",
            HELPER_CMD,
            &events
        ));
        // 无 [[hooks]] 段 → 不核验
        assert!(!hooks_toml_verified(
            "[other]\nk = 1\n",
            HELPER_CMD,
            &events
        ));
    }

    #[test]
    fn kimi_user_entries_are_never_touched() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        std::fs::write(
            &cfg,
            "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"my-own-listener\"\n",
        )
        .unwrap();
        let events = KimiAdapter.hook_events();
        let (added, migrated) =
            register_kimi_hooks_in_file(&cfg, &events, SCRIPT, &kimi_spec()).unwrap();
        assert_eq!((added, migrated), (2, 0), "用户条目不计入我方账目");
        let parsed: toml::Value = toml::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let hooks = parsed["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 3);
        assert_eq!(
            hooks[0]["command"].as_str(),
            Some("my-own-listener"),
            "用户条目原样"
        );
    }

    // ---------- matcher 迁移（我方条目 matcher 漂移修复） ----------

    #[test]
    fn claude_stale_matcher_entry_is_repaired_and_user_matcher_untouched() {
        // 我方 Notification 条目 matcher 为空（历史形态/漂移）→ 原地改写为
        // permission_prompt 计入迁移；同事件用户条目的自有 matcher 不动
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("settings.json");
        std::fs::write(
            &cfg,
            serde_json::json!({"hooks": {"Notification": [
                { "matcher": "", "hooks": [{ "type": "command", "command": HELPER_CMD }] },
                { "matcher": "idle_prompt", "hooks": [{ "type": "command", "command": "user-own" }] }
            ]}})
            .to_string(),
        )
        .unwrap();

        let (added, migrated) = register_hooks_in_file(
            &cfg,
            &["Notification"],
            true,
            SCRIPT,
            &claude_spec(),
            &[("Notification", "permission_prompt")],
        )
        .unwrap();
        assert_eq!((added, migrated), (0, 1), "仅 matcher 修复计入迁移");
        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let entries = out["hooks"]["Notification"].as_array().unwrap();
        assert_eq!(entries[0]["matcher"], "permission_prompt", "我方条目修复");
        assert_eq!(entries[1]["matcher"], "idle_prompt", "用户 matcher 不动");
        assert_eq!(entries[1]["hooks"][0]["command"], "user-own");
        // 修复后重跑 → 稳定态
        let (added2, migrated2) = register_hooks_in_file(
            &cfg,
            &["Notification"],
            true,
            SCRIPT,
            &claude_spec(),
            &[("Notification", "permission_prompt")],
        )
        .unwrap();
        assert_eq!((added2, migrated2), (0, 0));
    }

    /// **UTF-8 BOM 兼容回归**（2026-10-11 评审 Important 2）：Windows 编辑器写出的
    /// 配置带 `EF BB BF` 前缀——注册必须照常成功（2026-10-10 22:16 实机：codex
    /// hooks.json 带 BOM → 每次启动「解析配置文件失败」）。还原动作：把
    /// `read_user_config_text` 的剥 BOM 去掉 → 本用例先红。
    #[test]
    fn register_tolerates_utf8_bom_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("hooks.json");
        let body = serde_json::json!({"hooks": {}}).to_string();
        let mut with_bom = "\u{feff}".as_bytes().to_vec();
        with_bom.extend_from_slice(body.as_bytes());
        std::fs::write(&cfg, &with_bom).unwrap();

        let (added, _) = register_hooks_in_file(
            &cfg,
            &["Notification"],
            true,
            SCRIPT,
            &claude_spec(),
            &[("Notification", "permission_prompt")],
        )
        .expect("带 BOM 的配置必须照常注册成功");
        assert!(added > 0, "BOM 不应吞掉注册");
        // 注册后的文件仍合法 JSON（读回验证）
        let reread: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap())
                .expect("注册产物应是合法 JSON");
        assert!(reread.get("hooks").is_some());
    }
}

/// T5 信号健康度：核心纯逻辑（tempdir 事件目录 + 注入闭包/内存库，零触真实
/// ~/.tuvis）与 codex 一次性通知 KV 标志
#[cfg(test)]
mod signal_health_tests {
    use super::*;
    use crate::database::dao::settings::{get_setting_conn, set_setting_conn};
    use crate::session::{AgentType, ProcessForm, Session, SessionStatus};
    use std::io::Write;

    /// 内存库（settings 表就绪），供 KV 一次性通知标志断言
    fn mem_conn() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn
    }

    /// 写事件文件（文件名 = session_id；last_event_at 定值供断言）
    fn write_event(dir: &std::path::Path, sid: &str, age_secs: i64) {
        let ts = chrono::Utc::now().timestamp() - age_secs;
        let body = format!(
            r#"{{"event":"Stop","session_id":"{sid}","cwd":"/tmp","ts":{ts},"last_event_at":"2026-09-20T00:00:00Z"}}"#
        );
        let mut f = std::fs::File::create(dir.join(format!("{sid}.json"))).unwrap();
        f.write_all(body.as_bytes()).unwrap();
    }

    /// 测试会话构造（15 字段全列；Session 无 Default）
    fn session(tool: AgentType, id: &str, status: SessionStatus) -> Session {
        Session {
            id: id.to_string(),
            agent_type: tool,
            project_name: "proj".to_string(),
            project_path: "/proj".to_string(),
            title: None,
            git_branch: None,
            github_url: None,
            status,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-09-20T00:00:00Z".to_string(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
            pending_object_id: None,
            status_uncertain: None,
            status_reason: None,
        }
    }

    fn tools() -> Vec<(&'static str, &'static str)> {
        vec![("codex", "Codex"), ("claude", "Claude Code")]
    }

    /// 注册 KV 真（codex 注册、claude 未注册）× 事件目录有该工具会话事件
    /// → registered=true、has_active=true、last_event_at=Some（正常态）
    #[test]
    fn registered_with_matching_session_event_reports_last_event() {
        let tmp = tempfile::tempdir().unwrap();
        write_event(tmp.path(), "codex-sid-1", 0);
        write_event(tmp.path(), "codex-sid-1", 0); // 同键覆盖（helper 语义），不重复
        let events = read_hook_events_from(tmp.path());
        let sessions = vec![
            session(AgentType::Codex, "codex-sid-1", SessionStatus::Processing),
            session(AgentType::Claude, "claude-sid-9", SessionStatus::Idle),
        ];
        let registered_of = |tool_id: &str| tool_id == "codex"; // codex 已注册，claude 未注册
        let out = compute_tool_signal_health(&tools(), &registered_of, &events, &sessions);
        assert_eq!(out.len(), 2);
        let codex = out.iter().find(|h| h.tool_id == "codex").unwrap();
        assert!(codex.registered);
        assert!(codex.has_active_sessions);
        assert_eq!(codex.last_event_at.as_deref(), Some("2026-09-20T00:00:00Z"));
        assert_eq!(codex.label, "Codex");
        let claude = out.iter().find(|h| h.tool_id == "claude").unwrap();
        assert!(!claude.registered);
        assert!(!claude.has_active_sessions, "Idle 会话不算活跃");
    }

    /// 注册真 × 事件目录空 × 有活跃会话 → last_event_at=None + has_active=true
    ///（前端待办态「需信任」的判据输入）
    #[test]
    fn registered_active_session_zero_events_is_todo_input() {
        let tmp = tempfile::tempdir().unwrap(); // 目录存在但无事件文件
        let events = read_hook_events_from(tmp.path());
        let sessions = vec![session(
            AgentType::Codex,
            "codex-sid-2",
            SessionStatus::Waiting,
        )];
        let registered_of = |_tool_id: &str| true;
        let out = compute_tool_signal_health(&tools(), &registered_of, &events, &sessions);
        let codex = out.iter().find(|h| h.tool_id == "codex").unwrap();
        assert!(codex.registered);
        assert!(codex.has_active_sessions);
        assert!(codex.last_event_at.is_none());
    }

    /// 注册假 × 事件目录有事件 → registered=false（未注册态与事件无关）
    #[test]
    fn unregistered_reports_false_even_with_events() {
        let tmp = tempfile::tempdir().unwrap();
        write_event(tmp.path(), "codex-sid-3", 0);
        let events = read_hook_events_from(tmp.path());
        let sessions = vec![session(
            AgentType::Codex,
            "codex-sid-3",
            SessionStatus::Waiting,
        )];
        let registered_of = |_tool_id: &str| false;
        let out = compute_tool_signal_health(&tools(), &registered_of, &events, &sessions);
        let codex = out.iter().find(|h| h.tool_id == "codex").unwrap();
        assert!(!codex.registered);
        assert_eq!(codex.last_event_at.as_deref(), Some("2026-09-20T00:00:00Z"));
    }

    /// 会话归属相关性：事件只归属 session_id 匹配的工具——claude 会话的事件
    /// 不得漏计到同场出卡的 codex 头上（否则 codex 会因别家事件伪装「正常」）
    #[test]
    fn events_do_not_leak_across_tools() {
        let tmp = tempfile::tempdir().unwrap();
        write_event(tmp.path(), "claude-sid-a", 0);
        let events = read_hook_events_from(tmp.path());
        let sessions = vec![
            session(AgentType::Claude, "claude-sid-a", SessionStatus::Idle),
            session(AgentType::Codex, "codex-sid-b", SessionStatus::Processing),
        ];
        let registered_of = |_tool_id: &str| true;
        let out = compute_tool_signal_health(&tools(), &registered_of, &events, &sessions);
        let codex = out.iter().find(|h| h.tool_id == "codex").unwrap();
        assert!(codex.last_event_at.is_none(), "claude 的事件不得归属 codex");
        assert!(codex.has_active_sessions);
        let claude = out.iter().find(|h| h.tool_id == "claude").unwrap();
        assert_eq!(
            claude.last_event_at.as_deref(),
            Some("2026-09-20T00:00:00Z")
        );
    }

    /// 同工具多事件取 ts 最大者（多会话并发时最近一条生效）
    #[test]
    fn multiple_events_pick_latest_by_ts() {
        let tmp = tempfile::tempdir().unwrap();
        write_event(tmp.path(), "codex-sid-old", 20);
        write_event(tmp.path(), "codex-sid-new", 1);
        let events = read_hook_events_from(tmp.path());
        let sessions = vec![
            session(AgentType::Codex, "codex-sid-old", SessionStatus::Idle),
            session(AgentType::Codex, "codex-sid-new", SessionStatus::Idle),
        ];
        let registered_of = |_tool_id: &str| true;
        let out = compute_tool_signal_health(&tools(), &registered_of, &events, &sessions);
        let codex = out.iter().find(|h| h.tool_id == "codex").unwrap();
        assert!(codex.last_event_at.is_some());
        // Idle 会话不算活跃，但事件归属照常成立（正常态展示）
        assert!(!codex.has_active_sessions);
    }

    /// codex 信任门操作卡 KV 状态机（2A）：enqueue 写入门 / should_show 展示门 /
    /// ack 销账 / snooze（X 仅藏窗、无写入路径）。走真实 *_conn 路径——键名/
    /// 条件改错时本测试同步变红，不复刻逻辑
    #[test]
    fn codex_notice_kv_state_machine() {
        let conn = mem_conn();
        let pending = |c: &rusqlite::Connection| get_setting_conn(c, CODEX_NOTICE_PENDING_KEY);
        let shown = |c: &rusqlite::Connection| get_setting_conn(c, CODEX_NOTICE_SHOWN_KEY);

        // 首次注册（两键缺省）→ 置 pending，展示门命中（会弹）
        enqueue_codex_trust_notice_conn(&conn);
        assert_eq!(pending(&conn).as_deref(), Some("true"));
        assert!(codex_notice_should_show(
            pending(&conn).as_deref(),
            shown(&conn).as_deref()
        ));

        // snooze（X 关闭）：后端无写入路径（前端仅藏窗）→ 两 KV 原样保留，
        // 展示门持续命中（下次启动再弹）。本块不调用任何写函数即是要测的语义
        assert!(codex_notice_should_show(
            pending(&conn).as_deref(),
            shown(&conn).as_deref()
        ));
        assert_eq!(pending(&conn).as_deref(), Some("true"));

        // ack（「复制命令」/「不再提醒」）：置 shown + 清 pending → 展示门关闭
        ack_codex_trust_notice_conn(&conn);
        assert_eq!(shown(&conn).as_deref(), Some("true"));
        assert_eq!(pending(&conn).as_deref(), Some("false"));
        assert!(!codex_notice_should_show(
            pending(&conn).as_deref(),
            shown(&conn).as_deref()
        ));

        // 老用户（shown=true）永不弹：后续注册（重启/重注册）不得再置 pending
        enqueue_codex_trust_notice_conn(&conn);
        assert_eq!(
            pending(&conn).as_deref(),
            Some("false"),
            "已销账后不得再登记 pending（一次性）"
        );

        // 升级场景：存量 pending=true 且无 shown（旧版 enqueue 后未及消费）→ 会弹
        let old = mem_conn();
        set_setting_conn(&old, CODEX_NOTICE_PENDING_KEY, "true");
        assert!(codex_notice_should_show(
            pending(&old).as_deref(),
            shown(&old).as_deref()
        ));

        // 半态脏数据防御：销账落 shown 时残留 pending="true"（双写非原子）→ 不弹
        assert!(!codex_notice_should_show(Some("true"), Some("true")));
        // 判定纯函数边界：shown 缺省/"false" 都算未销账（防半态脏数据卡死提醒）
        assert!(codex_notice_should_enqueue(None));
        assert!(codex_notice_should_enqueue(Some("false")));
        assert!(!codex_notice_should_enqueue(Some("true")));
    }

    /// 1A 未注册原因判定：kimi 且未注册且 helper 探测不到 → "helperNotShipped"
    /// （macOS 发布包不随附 helper 的设计内状态）；其余组合 → None——kimi 未注册
    /// 但 helper 在场是注册失败（用户需排查）而非分发缺口；已注册行/非 kimi 不带原因
    #[test]
    fn unregistered_reason_only_for_kimi_without_helper() {
        assert_eq!(
            unregistered_reason_for("kimi", false, false).as_deref(),
            Some(UNREGISTERED_REASON_HELPER_NOT_SHIPPED)
        );
        assert_eq!(
            unregistered_reason_for("kimi", false, true),
            None,
            "helper 在场的未注册是注册失败，不是分发缺口"
        );
        assert_eq!(
            unregistered_reason_for("kimi", true, false),
            None,
            "已注册行不带原因"
        );
        assert_eq!(
            unregistered_reason_for("codex", false, false),
            None,
            "其余工具未注册不带原因（值域本批仅 kimi 分支）"
        );
    }

    /// P2 任务 2：Antigravity `~/.gemini/config/hooks.json` 幂等合并/卸载与安全红线。
    #[test]
    fn agy_p2_hooks() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let config_path = antigravity_hooks_config_path(home);
        let helper_path = home.join(".tuvis").join("bin").join("tuvis-hook-listener");
        let events = crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS;

        // 默认事件集绝不包含 PreToolUse（H3）
        assert!(!events.contains(&"PreToolUse"));
        assert!(
            register_antigravity_hooks_in_file(
                &config_path,
                &["SessionStart", "PreToolUse"],
                &helper_path
            )
            .is_err(),
            "默认注册函数必须拒绝 PreToolUse（H3）"
        );

        // 预置用户原有与插件处理器（含 PostToolUse 同 matcher 组下的用户自有 hook）
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let seed = serde_json::json!({
            "hooks": {
                "Stop": [
                    {
                        "name": "user-custom-stop",
                        "command": "/usr/local/bin/my-stop-hook"
                    }
                ],
                "PostToolUse": [
                    {
                        "matcher": ".*",
                        "hooks": [
                            {
                                "name": "user-post-tool",
                                "command": "/usr/local/bin/user-post-tool"
                            }
                        ]
                    }
                ],
                "PreToolUse": [
                    {
                        "name": "plugin-guard",
                        "command": "/opt/plugin/guard"
                    }
                ]
            },
            "otherUserKey": {"keep": true}
        });
        std::fs::write(
            &config_path,
            format!("\u{feff}{}", serde_json::to_string_pretty(&seed).unwrap()),
        )
        .unwrap();

        // 首次合并写入（含 UTF-8 BOM 输入兼容）
        let r1 = register_antigravity_hooks_in_file(&config_path, events, &helper_path)
            .expect("首次合并安装（含 BOM 原文件）应成功");
        assert_eq!(r1.added, events.len());
        assert_eq!(r1.updated, 0);
        assert!(antigravity_hooks_verified(
            &config_path,
            events,
            &helper_path
        ));

        // 检查合并后结构：无 BOM、保留用户条目和其它键，绝不新增 PreToolUse
        let raw1 = std::fs::read_to_string(&config_path).unwrap();
        assert!(!raw1.starts_with('\u{feff}'), "写回后不应保留 UTF-8 BOM");
        let v1: serde_json::Value = serde_json::from_str(&raw1).unwrap();
        assert_eq!(v1["otherUserKey"]["keep"], true);
        assert_eq!(v1["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(v1["hooks"]["PreToolUse"][0]["name"], "plugin-guard");
        let stop_entries = v1["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(
            stop_entries.len(),
            2,
            "Stop 应保留用户条目 + 我方扁平独立条目"
        );
        assert_eq!(
            stop_entries[1]["type"], "command",
            "新写入的 Antigravity Hook 处理器必须包含 type=command"
        );

        // PostToolUse 必须使用 { matcher, hooks: [...] } 嵌套结构
        let ptu_groups = v1["hooks"]["PostToolUse"].as_array().unwrap();
        assert_eq!(ptu_groups.len(), 1, "应合并到同 matcher 组");
        assert_eq!(ptu_groups[0]["matcher"], ".*");
        let ptu_hooks = ptu_groups[0]["hooks"].as_array().unwrap();
        assert_eq!(
            ptu_hooks.len(),
            2,
            "PostToolUse 同 matcher 组应含用户 hook + 我方 hook"
        );
        assert_eq!(
            ptu_hooks[1]["type"], "command",
            "嵌套工具事件处理器同样必须包含 type=command"
        );

        // 重复安装：幂等，绝不产生重复条目（防 8→16）
        let r2 = register_antigravity_hooks_in_file(&config_path, events, &helper_path)
            .expect("重复安装应幂等");
        assert_eq!(r2.added, 0);
        assert_eq!(r2.updated, 0);

        // 兼容旧条目（缺少 type 字段）：核验通过，再次注册原地补齐 type=command
        let mut legacy_doc = v1.clone();
        legacy_doc["hooks"]["Stop"][1]
            .as_object_mut()
            .unwrap()
            .remove("type");
        let legacy_path = home
            .join(".gemini")
            .join("config")
            .join("legacy-hooks.json");
        std::fs::write(
            &legacy_path,
            serde_json::to_string_pretty(&legacy_doc).unwrap(),
        )
        .unwrap();
        assert!(
            antigravity_hooks_verified(&legacy_path, events, &helper_path),
            "缺少 type 的旧条目核验仍应兼容"
        );
        let r_upgrade = register_antigravity_hooks_in_file(&legacy_path, events, &helper_path)
            .expect("旧条目原地补齐 type 应成功");
        assert_eq!(r_upgrade.added, 0);
        assert_eq!(r_upgrade.updated, 1);
        let upgraded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&legacy_path).unwrap()).unwrap();
        assert_eq!(upgraded["hooks"]["Stop"][1]["type"], "command");
        let v2: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(v2["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(
            v2["hooks"]["PostToolUse"][0]["hooks"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // 卸载仅移除我方独立命名且命令路径归属 <tuvis_home>/.tuvis/bin/tuvis-hook-listener 的条目
        // 先插入一条同名但路径不归属我方的伪造/用户条目，验证不会被误删
        let mut v_with_foreign = v2.clone();
        v_with_foreign["hooks"]["Stop"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "name": ANTIGRAVITY_HOOK_HANDLER_NAME,
                "command": "/somewhere/else/not-tuvis-helper"
            }));
        std::fs::write(
            &config_path,
            serde_json::to_string_pretty(&v_with_foreign).unwrap(),
        )
        .unwrap();

        let removed =
            unregister_antigravity_hooks_in_file(&config_path, &helper_path).expect("卸载应成功");
        assert_eq!(removed, events.len(), "应仅移除我方注册的条目数");
        assert!(!antigravity_hooks_verified(
            &config_path,
            events,
            &helper_path
        ));

        let v3: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        let stop_after = v3["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(
            stop_after.len(),
            2,
            "用户自定义与路径不匹配的条目都必须保留"
        );
        assert_eq!(v3["hooks"]["PreToolUse"][0]["name"], "plugin-guard");
        // PostToolUse 卸载后同 matcher 组下的用户 hook 必须保留
        let ptu_after = v3["hooks"]["PostToolUse"][0]["hooks"].as_array().unwrap();
        assert_eq!(ptu_after.len(), 1);
        assert_eq!(ptu_after[0]["name"], "user-post-tool");

        // 若 PostToolUse 组仅含我方条目，卸载时应移除整个空 matcher 组
        let solo_path = home.join(".gemini").join("config").join("solo-hooks.json");
        register_antigravity_hooks_in_file(&solo_path, &["PostToolUse"], &helper_path).unwrap();
        assert_eq!(
            unregister_antigravity_hooks_in_file(&solo_path, &helper_path).unwrap(),
            1
        );
        let v_solo: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&solo_path).unwrap()).unwrap();
        assert!(
            v_solo["hooks"].get("PostToolUse").is_none(),
            "清空后应移除空 PostToolUse matcher 组"
        );

        // 非法 JSON 原文件拒绝覆盖
        let bad_path = home.join(".gemini").join("config").join("bad-hooks.json");
        std::fs::write(&bad_path, "{ not valid json").unwrap();
        assert!(register_antigravity_hooks_in_file(&bad_path, events, &helper_path).is_err());
        assert_eq!(
            std::fs::read_to_string(&bad_path).unwrap(),
            "{ not valid json",
            "非法 JSON 原文件必须原样保留，禁止覆盖"
        );
        assert!(unregister_antigravity_hooks_in_file(&bad_path, &helper_path).is_err());
    }
}
