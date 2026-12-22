//! Antigravity CLI `statusLine` 观察通道（S11）。
//!
//! 硬约束：
//! - 不覆盖用户已有的自定义 `statusLine` 配置（降级为只用 Hook + 摘要库）；
//! - 启用时设置 `stack_with_default: true` 与内置状态行共存；
//! - 不依赖会被 macOS 宿主剥离的未知私有配置键（所有权仅通过命令路径归属判断）；
//! - Windows 路径含空格、引号或非 ASCII（中文等）时安装自检拒绝不安全命令形态；
//! - 忽略启动时 `conversation_id` 为空或非法（含路径穿越字符）的帧；
//! - 缺失 `task_count` 保持 `None`，绝不补零；
//! - 原子写盘到 `<events_dir>/ag-statusline-<sanitized_session>.json`；
//! - 长时间无新帧不作为进程退出依据。

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::monitor::hook_listener;

/// 同进程并发写盘临时文件序号，防竞态。
static STATUSLINE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 状态行文件名前缀（与 `hook_listener` 单一事实源同源）。
pub const STATUSLINE_FILE_PREFIX: &str = hook_listener::STATUSLINE_FILE_PREFIX;

/// 帧结构：记录 CLI `statusLine` 观察到的轻状态快照，不包含正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusLineFrame {
    pub conversation_id: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub cycle_mode: Option<String>,
    #[serde(default)]
    pub artifact_count: Option<u64>,
    #[serde(default)]
    pub tool_confirmation_pending: Option<bool>,
    /// 缺失保持 `None`，绝不补零（P0-B M-B13 / W-B13）。
    #[serde(default)]
    pub task_count: Option<u64>,
    /// 从 `subagents` 数组提取：若任一子任务处于 `running`/`working` 则为 `Some(true)`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_running_subagent: Option<bool>,
    /// 观察时间戳（unix 秒），仅用于时序诊断/代际比对，不作为进程退出判据。
    pub ts: i64,
    /// 可选宿主代际时间戳（unix 秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_ts: Option<i64>,
}

/// 命令安全自检拒绝原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusLineCommandRejectReason {
    Empty,
    ContainsQuotes,
    WindowsContainsWhitespace,
    WindowsContainsNonAscii,
}

impl StatusLineCommandRejectReason {
    pub fn as_code(self) -> &'static str {
        match self {
            Self::Empty => "STATUSLINE_CMD_EMPTY",
            Self::ContainsQuotes => "STATUSLINE_CMD_QUOTES_UNSAFE",
            Self::WindowsContainsWhitespace => "STATUSLINE_CMD_WIN_WHITESPACE",
            Self::WindowsContainsNonAscii => "STATUSLINE_CMD_WIN_NON_ASCII",
        }
    }
}

/// 安装结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusLineInstallOutcome {
    /// 首次写入并开启 `stack_with_default: true`。
    Installed,
    /// 已是我方托管条目，原地更新或保持幂等。
    AlreadyManaged { updated: bool },
    /// 检测到用户自定义状态行：不覆盖，降级为只用 Hook + 摘要库。
    SkippedUserCustom,
}

/// 配置健康状态（供设置页信号健康度读取）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusLineConfigState {
    Missing,
    Managed,
    UserCustom,
    InvalidJson,
}

impl StatusLineConfigState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Managed => "managed",
            Self::UserCustom => "userCustom",
            Self::InvalidJson => "invalidJson",
        }
    }
}

pub(crate) static SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// CLI `statusLine` 配置文件路径：`<home>/.gemini/antigravity-cli/settings.json`。
pub(crate) fn statusline_config_path(home: &Path) -> PathBuf {
    home.join(".gemini")
        .join("antigravity-cli")
        .join("settings.json")
}

/// 校检 `statusLine` 命令形态安全性。
///
/// Windows 实机（P0-B WIN-SL-01..06）证实：特定带空格、引号或中文路径的命令形态
/// 会导致宿主启动状态行失败，因此在安装前自检拒绝。
pub fn validate_statusline_command_for_platform(
    command: &str,
    is_windows: bool,
) -> Result<(), StatusLineCommandRejectReason> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err(StatusLineCommandRejectReason::Empty);
    }
    if trimmed.contains('"') || trimmed.contains('\'') {
        return Err(StatusLineCommandRejectReason::ContainsQuotes);
    }
    if is_windows {
        if trimmed.chars().any(|c| c.is_whitespace()) {
            return Err(StatusLineCommandRejectReason::WindowsContainsWhitespace);
        }
        if !trimmed.is_ascii() {
            return Err(StatusLineCommandRejectReason::WindowsContainsNonAscii);
        }
    }
    Ok(())
}

/// 从 CLI `statusLine` 传入的 JSON 帧解析轻状态。
///
/// - 忽略启动空 `conversation_id` 或包含路径穿越字符的帧（返回 `None`）；
/// - 缺失 `task_count` 保持 `None`，绝不补零；
/// - 兼容 `snake_case` 与 `camelCase` 键名。
pub fn parse_statusline_frame(
    raw: &str,
    ts: i64,
    generation_ts: Option<i64>,
) -> Option<StatusLineFrame> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let conversation_id = v
        .get("conversation_id")
        .or_else(|| v.get("conversationId"))
        .and_then(|x| x.as_str())?
        .trim()
        .to_string();
    if !hook_listener::session_id_allowed(&conversation_id) {
        return None;
    }

    let status = v
        .get("agent_state")
        .or_else(|| v.get("agentState"))
        .or_else(|| v.get("status"))
        .and_then(|x| x.as_str())
        .map(ToOwned::to_owned);
    let cycle_mode = v
        .get("cycle_mode")
        .or_else(|| v.get("cycleMode"))
        .and_then(|x| x.as_str())
        .map(ToOwned::to_owned);
    let artifact_count = v
        .get("artifact_count")
        .or_else(|| v.get("artifactCount"))
        .and_then(|x| x.as_u64());
    let tool_confirmation_pending = v
        .get("tool_confirmation_pending")
        .or_else(|| v.get("toolConfirmationPending"))
        .and_then(|x| x.as_bool());
    let task_count = v
        .get("task_count")
        .or_else(|| v.get("taskCount"))
        .and_then(|x| x.as_u64());
    let has_running_subagent = hook_listener::parse_subagents_running(&v);

    Some(StatusLineFrame {
        conversation_id,
        status,
        cycle_mode,
        artifact_count,
        tool_confirmation_pending,
        task_count,
        has_running_subagent,
        ts,
        generation_ts,
    })
}

/// 生成受白名单保护的状态行文件名路径：`<events_dir>/ag-statusline-<session_id>.json`。
pub fn statusline_file_path(events_dir: &Path, conversation_id: &str) -> Option<PathBuf> {
    if !hook_listener::session_id_allowed(conversation_id) {
        return None;
    }
    Some(events_dir.join(format!("{STATUSLINE_FILE_PREFIX}{conversation_id}.json")))
}

/// 原子写盘状态行帧（同目录临时文件 + rename 覆盖，无半截文件残留）。
pub fn write_statusline_frame(
    events_dir: &Path,
    frame: &StatusLineFrame,
) -> std::io::Result<PathBuf> {
    let dst = statusline_file_path(events_dir, &frame.conversation_id).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid conversation_id for statusline frame",
        )
    })?;
    fs::create_dir_all(events_dir)?;
    let body = serde_json::to_string(frame).map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("serialize err: {e}"),
        )
    })?;
    let seq = STATUSLINE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = events_dir.join(format!(
        "{STATUSLINE_FILE_PREFIX}{}.{}.{seq}.tmp",
        frame.conversation_id,
        std::process::id()
    ));
    fs::write(&tmp, body.as_bytes())?;
    if let Err(e) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(dst)
}

/// 读取最近一次写入的状态行帧。
///
/// **重要语义**：无论距今多久未收到新帧，本函数仅按原样返回快照（或缺失返回 `None`）；
/// **绝不得**将长时间无新帧视为进程退出依据（P0-B WIN-SL 实证：空闲期可能长时间零推送）。
pub fn read_statusline_frame(events_dir: &Path, conversation_id: &str) -> Option<StatusLineFrame> {
    let path = statusline_file_path(events_dir, conversation_id)?;
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// 读取 `events_dir` 下全部 `ag-statusline-*.json` 状态行快照帧。
///
/// 忽略临时文件（`*.tmp`）、非法 JSON 与空/非法 `conversation_id` 帧；
/// 绝不将帧年龄作为进程退出依据。
pub fn read_all_statusline_frames(events_dir: &Path) -> Vec<StatusLineFrame> {
    let Ok(entries) = fs::read_dir(events_dir) else {
        return Vec::new();
    };
    let mut frames = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with(STATUSLINE_FILE_PREFIX) || !name.ends_with(".json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<StatusLineFrame>(&raw) else {
            continue;
        };
        if !hook_listener::session_id_allowed(&frame.conversation_id) {
            continue;
        }
        frames.push(frame);
    }
    frames
}

/// 仅通过命令路径归属判定是否由 Tuvis 托管（不依赖会被 macOS 宿主剥离的未知私有配置键）。
fn command_is_owned_by_tuvis(cmd: &str, expected_helper_prefix: &Path) -> bool {
    let actual = crate::monitor::hooks::normalize_hook_cmd_path(cmd);
    let expected =
        crate::monitor::hooks::normalize_hook_cmd_path(&expected_helper_prefix.to_string_lossy());
    if actual.is_empty() || expected.is_empty() {
        return false;
    }
    actual == expected
}

fn load_config_json(config_path: &Path) -> Result<serde_json::Value, String> {
    if !config_path.exists() {
        return Ok(serde_json::json!({}));
    }
    let content = crate::monitor::hooks::read_user_config_text(config_path)
        .map_err(|e| format!("STATUSLINE_READ_FAIL: 读取配置失败: {e}"))?;
    if content.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    let doc: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| format!("STATUSLINE_PARSE_JSON: 配置文件非法 JSON，拒绝覆盖: {e}"))?;
    if !doc.is_object() {
        return Err("STATUSLINE_PARSE_JSON: 配置根节点必须是对象，拒绝覆盖".into());
    }
    Ok(doc)
}

/// 安全安装 CLI `statusLine`：
/// - 先做平台命令安全自检；
/// - 非法 JSON 拒绝覆盖；
/// - 存在用户自定义 `statusLine`（命令路径不归属 `helper_path`）时**不覆盖**，返回
///   [`StatusLineInstallOutcome::SkippedUserCustom`]；
/// - 写入标准字段 `command` + `stack_with_default: true`，不添加会被 Mac 剥离的未知私有键。
pub fn install_statusline_in_file(
    config_path: &Path,
    helper_path: &Path,
    is_windows: bool,
) -> Result<StatusLineInstallOutcome, String> {
    install_statusline_with_writer(config_path, helper_path, is_windows, write_config_pretty)
}

pub(crate) fn install_statusline_with_writer(
    config_path: &Path,
    helper_path: &Path,
    is_windows: bool,
    write: impl FnOnce(&Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> Result<StatusLineInstallOutcome, String> {
    let _guard = SETTINGS_LOCK.lock().map_err(|_| "settings unavailable")?;
    let cmd = helper_path.to_string_lossy().replace('\\', "/");
    validate_statusline_command_for_platform(&cmd, is_windows).map_err(|r| match r {
        StatusLineCommandRejectReason::Empty => {
            "STATUSLINE_CMD_EMPTY: statusLine 命令为空".to_string()
        }
        StatusLineCommandRejectReason::ContainsQuotes => {
            "STATUSLINE_CMD_QUOTES_UNSAFE: statusLine 命令包含不安全引号".to_string()
        }
        StatusLineCommandRejectReason::WindowsContainsWhitespace => {
            "STATUSLINE_CMD_WIN_WHITESPACE: Windows statusLine 命令路径包含空白字符".to_string()
        }
        StatusLineCommandRejectReason::WindowsContainsNonAscii => {
            "STATUSLINE_CMD_WIN_NON_ASCII: Windows statusLine 命令路径包含非 ASCII 字符".to_string()
        }
    })?;

    let before = load_config_json(config_path)?;
    let mut doc = before.clone();
    let root = doc
        .as_object_mut()
        .ok_or_else(|| "STATUSLINE_PARSE_JSON: 配置根节点不是对象".to_string())?;

    let desired = serde_json::json!({
        "command": cmd,
        "stack_with_default": true,
    });

    if let Some(existing) = root.get("statusLine") {
        let existing_cmd = existing
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !command_is_owned_by_tuvis(existing_cmd, helper_path) {
            return Ok(StatusLineInstallOutcome::SkippedUserCustom);
        }
        if *existing == desired {
            return Ok(StatusLineInstallOutcome::AlreadyManaged { updated: false });
        }
        root.insert("statusLine".into(), desired);
        write(config_path, &before, &doc)?;
        return Ok(StatusLineInstallOutcome::AlreadyManaged { updated: true });
    }

    root.insert("statusLine".into(), desired);
    write(config_path, &before, &doc)?;
    Ok(StatusLineInstallOutcome::Installed)
}

/// 安全卸载 CLI `statusLine`：仅在 `statusLine.command` 归属 `helper_path` 时移除。
pub fn uninstall_statusline_in_file(
    config_path: &Path,
    helper_path: &Path,
) -> Result<bool, String> {
    uninstall_statusline_with_writer(config_path, helper_path, write_config_pretty)
}

pub(crate) fn uninstall_statusline_with_writer(
    config_path: &Path,
    helper_path: &Path,
    write: impl FnOnce(&Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> Result<bool, String> {
    let _guard = SETTINGS_LOCK.lock().map_err(|_| "settings unavailable")?;
    if !config_path.exists() {
        return Ok(false);
    }
    let before = load_config_json(config_path)?;
    let mut doc = before.clone();
    let Some(root) = doc.as_object_mut() else {
        return Ok(false);
    };
    let should_remove = root
        .get("statusLine")
        .and_then(|v| v.get("command"))
        .and_then(|v| v.as_str())
        .is_some_and(|cmd| command_is_owned_by_tuvis(cmd, helper_path));
    if !should_remove {
        return Ok(false);
    }
    root.remove("statusLine");
    write(config_path, &before, &doc)?;
    Ok(true)
}

/// 检测配置中的 `statusLine` 健康状态（只读，不写任何私有键）。
pub fn statusline_config_state_in_file(
    config_path: &Path,
    helper_path: &Path,
) -> StatusLineConfigState {
    if !config_path.exists() {
        return StatusLineConfigState::Missing;
    }
    let Ok(doc) = load_config_json(config_path) else {
        return StatusLineConfigState::InvalidJson;
    };
    let Some(sl) = doc.get("statusLine") else {
        return StatusLineConfigState::Missing;
    };
    let cmd = sl.get("command").and_then(|v| v.as_str()).unwrap_or("");
    if command_is_owned_by_tuvis(cmd, helper_path) {
        StatusLineConfigState::Managed
    } else {
        StatusLineConfigState::UserCustom
    }
}

pub(crate) fn write_config_pretty(
    config_path: &Path,
    _before: &serde_json::Value,
    doc: &serde_json::Value,
) -> Result<(), String> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("STATUSLINE_MKDIR_FAIL: 创建配置目录失败: {e}"))?;
    }
    let serialized = serde_json::to_string_pretty(doc)
        .map_err(|e| format!("STATUSLINE_SERIALIZE_FAIL: 序列化 statusLine 配置失败: {e}"))?;
    crate::linker::write_config_locked(config_path, &serialized)
        .map_err(|e| format!("STATUSLINE_WRITE_FAIL: 写入配置失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P2 任务 3：CLI `statusLine` 共存、防覆盖、帧解析与平台安全自检。
    #[test]
    fn agy_p2_statusline() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cfg_path = home
            .join(".gemini")
            .join("antigravity-cli")
            .join("settings.json");
        let events_dir = home.join(".tuvis").join("events");
        let safe_helper = home.join(".tuvis").join("bin").join("tuvis-hook-listener");

        // 1) 无用户自定义状态行：安装成功并开启 stack_with_default=true，且无未知私有键
        let outcome =
            install_statusline_in_file(&cfg_path, &safe_helper, false).expect("无冲突时应安装成功");
        assert_eq!(outcome, StatusLineInstallOutcome::Installed);
        assert_eq!(
            statusline_config_state_in_file(&cfg_path, &safe_helper),
            StatusLineConfigState::Managed
        );
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(v["statusLine"]["stack_with_default"], true);
        let obj = v["statusLine"].as_object().unwrap();
        assert_eq!(
            obj.len(),
            2,
            "只写官方 command + stack_with_default，不得依赖会被 Mac 剥离的未知私有键"
        );

        // 重复安装幂等
        assert_eq!(
            install_statusline_in_file(&cfg_path, &safe_helper, false).unwrap(),
            StatusLineInstallOutcome::AlreadyManaged { updated: false }
        );

        // 2) 卸载仅移除归属我方的条目
        assert!(uninstall_statusline_in_file(&cfg_path, &safe_helper).unwrap());
        assert_eq!(
            statusline_config_state_in_file(&cfg_path, &safe_helper),
            StatusLineConfigState::Missing
        );

        // 3) 存在用户自定义状态行：绝不覆盖，降级为只用 Hook + 摘要库
        let user_cfg = serde_json::json!({
            "statusLine": {
                "command": "/usr/local/bin/user-statusline",
                "stack_with_default": false
            }
        });
        fs::write(&cfg_path, serde_json::to_string_pretty(&user_cfg).unwrap()).unwrap();
        let skipped = install_statusline_in_file(&cfg_path, &safe_helper, false).unwrap();
        assert_eq!(skipped, StatusLineInstallOutcome::SkippedUserCustom);
        assert_eq!(
            statusline_config_state_in_file(&cfg_path, &safe_helper),
            StatusLineConfigState::UserCustom
        );
        let after: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(
            after["statusLine"]["command"],
            "/usr/local/bin/user-statusline"
        );
        assert!(
            !uninstall_statusline_in_file(&cfg_path, &safe_helper).unwrap(),
            "卸载绝不得删除用户自定义状态行"
        );

        // 4) Windows 路径含空格 / 引号 / 中文必须自检拒绝
        assert_eq!(
            validate_statusline_command_for_platform(
                "C:/Users/My Name/tuvis-hook-listener.exe",
                true
            ),
            Err(StatusLineCommandRejectReason::WindowsContainsWhitespace)
        );
        assert_eq!(
            validate_statusline_command_for_platform("\"C:/tuvis/tuvis-hook-listener.exe\"", true),
            Err(StatusLineCommandRejectReason::ContainsQuotes)
        );
        assert_eq!(
            validate_statusline_command_for_platform("C:/Users/张三/tuvis-hook-listener.exe", true),
            Err(StatusLineCommandRejectReason::WindowsContainsNonAscii)
        );
        assert!(validate_statusline_command_for_platform(
            "C:/tuvis/bin/tuvis-hook-listener.exe",
            true
        )
        .is_ok());

        // 5) 忽略启动空 conversation_id 帧与路径穿越帧
        assert!(
            parse_statusline_frame(r#"{"conversation_id":"","status":"idle"}"#, 100, None)
                .is_none()
        );
        assert!(parse_statusline_frame(
            r#"{"conversation_id":"../evil","status":"idle"}"#,
            100,
            None
        )
        .is_none());
        assert!(statusline_file_path(&events_dir, "../evil").is_none());

        // 6) 缺失 task_count 不补零（保持 None）
        let frame = parse_statusline_frame(
            r#"{
                "conversation_id": "conv_tui_1",
                "status": "reviewing",
                "cycle_mode": "plan",
                "artifact_count": 1,
                "tool_confirmation_pending": false
            }"#,
            1_700_000_000,
            Some(1_699_999_900),
        )
        .expect("合法帧应解析成功");
        assert_eq!(frame.task_count, None, "缺失 task_count 不得补零");
        assert_eq!(frame.cycle_mode.as_deref(), Some("plan"));

        // 7) 原子写盘与读取；长时间无新帧仍正常返回，不作为进程退出依据
        let written = write_statusline_frame(&events_dir, &frame).unwrap();
        assert_eq!(
            written.file_name().unwrap().to_string_lossy(),
            "ag-statusline-conv_tui_1.json"
        );
        let read_back = read_statusline_frame(&events_dir, "conv_tui_1")
            .expect("长时间无新帧仍可读取历史快照，不据此判退出");
        assert_eq!(read_back, frame);

        // 8) 带 UTF-8 BOM 的配置文件应能正常读取合并，写回后无 BOM
        let bom_cfg = home
            .join(".gemini")
            .join("antigravity-cli")
            .join("bom-settings.json");
        fs::write(&bom_cfg, "\u{feff}{\"theme\":\"dark\"}").unwrap();
        assert_eq!(
            install_statusline_in_file(&bom_cfg, &safe_helper, false).unwrap(),
            StatusLineInstallOutcome::Installed
        );
        let bom_after = fs::read_to_string(&bom_cfg).unwrap();
        assert!(
            !bom_after.starts_with('\u{feff}'),
            "写回后不应保留 UTF-8 BOM"
        );
        let bom_v: serde_json::Value = serde_json::from_str(&bom_after).unwrap();
        assert_eq!(bom_v["theme"], "dark");
        assert_eq!(bom_v["statusLine"]["stack_with_default"], true);
    }

    /// C2/C3 跨函数端到端锁：hook_listener 写入的 ag-statusline-*.json 与
    /// statusline::read_all_statusline_frames 100% 对齐，且 P0-B 实证样本
    /// agent_state / subagents 正确解析、缺失 task_count 保持 None。
    #[test]
    fn agy_p2_statusline_hook_listener_e2e_and_p0b_sample() {
        let tmp = tempfile::tempdir().unwrap();
        let events_dir = tmp.path().join("events");
        let raw_p0b = r#"{
            "conversation_id": "conv_p0b_real",
            "agent_state": "reviewing",
            "cycle_mode": "plan",
            "tool_confirmation_pending": true,
            "subagents": [{"status": "running"}],
            "generation_ts": 1700000000
        }"#;

        // 1) statusline.rs 直接解析 P0-B 样本
        let direct = parse_statusline_frame(raw_p0b, 1_700_000_010, Some(1_700_000_000))
            .expect("P0-B 样本应解析成功");
        assert_eq!(direct.status.as_deref(), Some("reviewing"));
        assert_eq!(direct.cycle_mode.as_deref(), Some("plan"));
        assert_eq!(direct.tool_confirmation_pending, Some(true));
        assert_eq!(direct.has_running_subagent, Some(true));
        assert_eq!(direct.task_count, None, "缺失 task_count 不得补零");

        // 2) hook_listener 解析 + 写盘 -> statusline::read_all_statusline_frames 读回
        let parsed = hook_listener::parse_statusline_stdin(raw_p0b)
            .expect("hook_listener 应解析 P0-B statusLine 样本");
        hook_listener::write_statusline_file(&events_dir, &parsed, 1_700_000_010).unwrap();

        let frames = read_all_statusline_frames(&events_dir);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], direct, "写侧与读侧 JSON 契约必须 100% 对齐");
    }
}

#[test]
fn agy_p4_t04_distinct_view() {
    assert_ne!(view_slot(12, 20), view_slot(12, 21));
    assert_ne!(view_slot(12, 20), view_slot(13, 20));
    assert!(view_slot(0, 20).is_none());
    assert!(view_slot(12, 0).is_none());
}

#[path = "views.rs"]
mod views;
pub use hook_listener::view::view_slot;
pub(crate) use views::{diagnose_live_view, live_view, ViewRefusal};
pub use views::{read_view_frames, ViewFrame};
