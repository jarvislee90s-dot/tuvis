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
    hook_listener::legacy_events::publish(&tmp, &dst, body.as_bytes())?;
    Ok(dst)
}

/// 读取最近一次写入的状态行帧。
///
/// **重要语义**：无论距今多久未收到新帧，本函数仅按原样返回快照（或缺失返回 `None`）；
/// **绝不得**将长时间无新帧视为进程退出依据（P0-B WIN-SL 实证：空闲期可能长时间零推送）。
pub fn read_statusline_frame(events_dir: &Path, conversation_id: &str) -> Option<StatusLineFrame> {
    let path = statusline_file_path(events_dir, conversation_id)?;
    let events = super::legacy_events::EventDirectory::open(events_dir)?;
    let raw = events.read(&path).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// 读取 `events_dir` 下全部 `ag-statusline-*.json` 状态行快照帧。
///
/// 忽略临时文件（`*.tmp`）、非法 JSON 与空/非法 `conversation_id` 帧；
/// 绝不将帧年龄作为进程退出依据。
pub fn read_all_statusline_frames(events_dir: &Path) -> Vec<StatusLineFrame> {
    let Some(events) = super::legacy_events::EventDirectory::open(events_dir) else {
        return Vec::new();
    };
    let Ok(entries) = events.entries() else {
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
        let Ok(raw) = events.read(&path) else {
            continue;
        };
        let Ok(frame) = serde_json::from_slice::<StatusLineFrame>(&raw) else {
            continue;
        };
        if !hook_listener::session_id_allowed(&frame.conversation_id) {
            continue;
        }
        frames.push(frame);
    }
    if events.current() {
        frames
    } else {
        Vec::new()
    }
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

/// 生成兔维斯受管状态行对象（只含官方字段）。
pub(crate) fn managed_statusline(helper_path: &Path) -> serde_json::Value {
    serde_json::json!({
        "command": helper_path.to_string_lossy().replace('\\', "/"),
        "stack_with_default": true,
    })
}

/// 仅把已核准的宿主规范化形态视为等效：只多一个空字符串 `type` 字段。
pub(crate) fn managed_statusline_equivalent(
    current: &serde_json::Value,
    expected: &serde_json::Value,
) -> bool {
    let (Some(cur), Some(exp)) = (current.as_object(), expected.as_object()) else {
        return false;
    };
    if exp
        .get("stack_with_default")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
        || exp
            .get("command")
            .and_then(serde_json::Value::as_str)
            .is_none()
        || exp.contains_key("type")
        || exp.len() != 2
    {
        return false;
    }
    if cur == exp {
        return true;
    }
    if cur.len() != 3 || cur.get("type").and_then(serde_json::Value::as_str) != Some("") {
        return false;
    }
    exp.iter().all(|(key, value)| cur.get(key) == Some(value))
}

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
type ConfigId = (u64, u64);

#[cfg(unix)]
fn config_id(meta: fs::Metadata, dir: bool) -> std::io::Result<ConfigId> {
    use std::os::unix::fs::MetadataExt;
    if (dir && !meta.is_dir()) || (!dir && (!meta.is_file() || meta.nlink() != 1)) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn config_handle_id(file: &fs::File, dir: bool) -> std::io::Result<ConfigId> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT,
        },
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: 借用仍存活的文件句柄，仅查询文件属性和身份。
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(std::io::Error::other)?;
    let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0) != dir
        || (!dir && (info.nNumberOfLinks != 1 || !file.metadata()?.is_file()))
        || info.dwVolumeSerialNumber == 0
        || id == 0
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok((u64::from(info.dwVolumeSerialNumber), id))
}

#[cfg(unix)]
fn config_handle_id(file: &fs::File, dir: bool) -> std::io::Result<ConfigId> {
    config_id(file.metadata()?, dir)
}

/// 只核对路径指向的对象。Windows 独占锁期间其它句柄不能读数据。
fn config_path_id(path: &Path, dir: bool) -> std::io::Result<ConfigId> {
    #[cfg(unix)]
    {
        config_id(path.symlink_metadata()?, dir)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let file = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        config_handle_id(&file, dir)
    }
}

/// 按 home → .gemini → antigravity-cli 验证并按需逐层创建，不能先沿链接建目录。
fn config_directories(path: &Path, create: bool) -> std::io::Result<Vec<ConfigId>> {
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut ids = Vec::with_capacity(3);
    if dir.ends_with(".gemini/antigravity-cli") {
        let gemini = dir.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        let home = gemini.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        ids.push(config_path_id(home, true)?);
        hook_listener::view::check_dir(gemini, create)?;
        ids.push(config_path_id(gemini, true)?);
    }
    hook_listener::view::check_dir(dir, create)?;
    ids.push(config_path_id(dir, true)?);
    Ok(ids)
}

fn read_config_handle(file: &mut fs::File) -> Result<String, String> {
    use std::io::{Read, Seek};
    let mut raw = String::new();
    let failure = |e: std::io::Error| format!("STATUSLINE_READ_FAIL: 读取配置失败: {e}");
    let len = file.metadata().map_err(failure)?.len();
    if len > MAX_CONFIG_BYTES {
        return Err("STATUSLINE_READ_FAIL: 配置超过上限".into());
    }
    file.rewind().map_err(failure)?;
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(failure)?;
    if raw.len() as u64 != len {
        return Err("STATUSLINE_STALE: 读取时配置已变化".into());
    }
    Ok(raw)
}

struct StrictJsonValue(serde_json::Value);

impl<'de> serde::Deserialize<'de> for StrictJsonValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StrictVisitor;
        impl<'de> serde::de::Visitor<'de> for StrictVisitor {
            type Value = StrictJsonValue;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Bool(value)))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Number(value.into())))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Number(value.into())))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
                let value = serde_json::Number::from_f64(value)
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null);
                Ok(StrictJsonValue(value))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::String(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::String(value)))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Null))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictJsonValue(serde_json::Value::Null))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut out = Vec::new();
                while let Some(StrictJsonValue(value)) = seq.next_element()? {
                    out.push(value);
                }
                Ok(StrictJsonValue(serde_json::Value::Array(out)))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut out = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if out.contains_key(&key) {
                        return Err(<A::Error as serde::de::Error>::custom(
                            "duplicate object key",
                        ));
                    }
                    let StrictJsonValue(value) = map.next_value::<StrictJsonValue>()?;
                    out.insert(key, value);
                }
                Ok(StrictJsonValue(serde_json::Value::Object(out)))
            }
        }
        deserializer.deserialize_any(StrictVisitor)
    }
}

pub(crate) fn parse_json_strict(raw: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str::<StrictJsonValue>(raw)
        .map(|StrictJsonValue(value)| value)
        .map_err(|error| error.to_string())
}

struct ConfigDocument(serde_json::Value);

impl<'de> serde::Deserialize<'de> for ConfigDocument {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct RootVisitor;
        impl<'de> serde::de::Visitor<'de> for RootVisitor {
            type Value = ConfigDocument;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut out = serde_json::Map::new();
                let mut statusline_seen = false;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "statusLine" {
                        if statusline_seen {
                            return Err(<A::Error as serde::de::Error>::custom(
                                "duplicate root statusLine key",
                            ));
                        }
                        statusline_seen = true;
                        let StrictJsonValue(value) = map.next_value::<StrictJsonValue>()?;
                        out.insert(key, value);
                    } else {
                        let value = map.next_value::<serde_json::Value>()?;
                        out.insert(key, value);
                    }
                }
                Ok(ConfigDocument(serde_json::Value::Object(out)))
            }
        }
        deserializer.deserialize_map(RootVisitor)
    }
}

pub(crate) fn parse_config(raw: &str) -> Result<serde_json::Value, String> {
    let content = raw.trim_start_matches('\u{feff}');
    if content.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    let doc = serde_json::from_str::<ConfigDocument>(content)
        .map_err(|e| format!("STATUSLINE_PARSE_JSON: 配置文件非法 JSON，拒绝覆盖: {e}"))?
        .0;
    if !doc.is_object() {
        return Err("STATUSLINE_PARSE_JSON: 配置根节点必须是对象，拒绝覆盖".into());
    }
    Ok(doc)
}

fn load_config_json(config_path: &Path) -> Result<serde_json::Value, String> {
    let open = || -> std::io::Result<fs::File> {
        config_directories(config_path, false)?;
        let file = hook_listener::view::open_regular(config_path, false)?;
        config_handle_id(&file, false)?;
        Ok(file)
    };
    let mut file = match open() {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(serde_json::json!({})),
        Err(e) => return Err(format!("STATUSLINE_READ_FAIL: 读取配置失败: {e}")),
    };
    parse_config(&read_config_handle(&mut file)?)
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

/// 一次状态行安装的确定性结果：`changed` 仅在实际写入且值与安装前不同时给出
/// `(before, written)`，由安装锁内取得，避免锁外回读认领用户后改的值。
pub(crate) struct StatusLineInstallSnapshot {
    pub outcome: StatusLineInstallOutcome,
    pub changed: Option<(Option<serde_json::Value>, serde_json::Value)>,
}

pub(crate) fn install_statusline_with_writer(
    config_path: &Path,
    helper_path: &Path,
    is_windows: bool,
    write: impl FnOnce(&Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> Result<StatusLineInstallOutcome, String> {
    install_statusline_with_writer_snapshot(config_path, helper_path, is_windows, write)
        .map(|snapshot| snapshot.outcome)
}

pub(crate) fn install_statusline_with_writer_snapshot(
    config_path: &Path,
    helper_path: &Path,
    is_windows: bool,
    write: impl FnOnce(&Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> Result<StatusLineInstallSnapshot, String> {
    let _guard = SETTINGS_LOCK.lock().map_err(|_| "settings unavailable")?;
    let desired = managed_statusline(helper_path);
    let cmd = desired
        .get("command")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    validate_statusline_command_for_platform(cmd, is_windows).map_err(|r| match r {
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

    let previous = root.get("statusLine").cloned();

    if let Some(existing) = root.get("statusLine") {
        let existing_cmd = existing
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !command_is_owned_by_tuvis(existing_cmd, helper_path) {
            return Ok(StatusLineInstallSnapshot {
                outcome: StatusLineInstallOutcome::SkippedUserCustom,
                changed: None,
            });
        }
        if managed_statusline_equivalent(existing, &desired) {
            return Ok(StatusLineInstallSnapshot {
                outcome: StatusLineInstallOutcome::AlreadyManaged { updated: false },
                changed: None,
            });
        }
        root.insert("statusLine".into(), desired.clone());
        write(config_path, &before, &doc)?;
        return Ok(StatusLineInstallSnapshot {
            outcome: StatusLineInstallOutcome::AlreadyManaged { updated: true },
            changed: Some((previous, desired)),
        });
    }

    root.insert("statusLine".into(), desired.clone());
    write(config_path, &before, &doc)?;
    Ok(StatusLineInstallSnapshot {
        outcome: StatusLineInstallOutcome::Installed,
        changed: Some((previous, desired)),
    })
}

/// 安全卸载 CLI `statusLine`：仅在 `statusLine.command` 归属 `helper_path` 时移除。
pub fn uninstall_statusline_in_file(
    config_path: &Path,
    helper_path: &Path,
) -> Result<bool, String> {
    uninstall_statusline_with_writer(config_path, helper_path, write_config_pretty)
}

/// 在配置写锁内比较当前 `statusLine` 是否等于 `expected`，相等才恢复为 `before`
/// （`before` 为 None 表示移除）。比较与写入同锁，避免覆盖并发外部修改。
/// 返回 `true` 表示已恢复，`false` 表示当前值已变化（保留用户修改）。
pub(crate) fn restore_statusline_if_unchanged(
    config_path: &Path,
    expected: &serde_json::Value,
    before: Option<&serde_json::Value>,
    write: impl FnOnce(&Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> Result<bool, String> {
    let _guard = SETTINGS_LOCK.lock().map_err(|_| "settings unavailable")?;
    if !config_path.exists() {
        return Ok(false);
    }
    let current = load_config_json(config_path)?;
    let Some(current_sl) = current.get("statusLine") else {
        return Ok(false);
    };
    if !managed_statusline_equivalent(current_sl, expected) {
        return Ok(false);
    }
    let mut doc = current.clone();
    let Some(root) = doc.as_object_mut() else {
        return Ok(false);
    };
    match before {
        Some(original) => {
            root.insert("statusLine".into(), original.clone());
        }
        None => {
            root.remove("statusLine");
        }
    }
    write(config_path, &current, &doc)?;
    Ok(true)
}

/// 在状态行配置锁内读取 `statusLine`，仅当其与 `desired` 相等且归属 helper 时返回（用于无快照补记前的原子确认）。
pub(crate) fn read_managed_statusline_if_matches(
    config_path: &Path,
    desired: &serde_json::Value,
    helper_path: &Path,
) -> Option<serde_json::Value> {
    let _guard = SETTINGS_LOCK.lock().ok()?;
    let doc = load_config_json(config_path).ok()?;
    let sl = doc.get("statusLine")?;
    if !managed_statusline_equivalent(sl, desired) {
        return None;
    }
    let cmd = sl.get("command").and_then(|v| v.as_str()).unwrap_or("");
    if command_is_owned_by_tuvis(cmd, helper_path) {
        Some(sl.clone())
    } else {
        None
    }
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

/// 首次创建不能预占正式路径。只有完整的同目录暂存文件可以无覆盖地成为配置。
#[cfg(any(target_vendor = "apple", target_os = "linux"))]
fn publish_new_config(temp: &Path, destination: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let name = |path: &Path| {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| std::io::ErrorKind::InvalidInput)
    };
    let src = name(temp)?;
    let dst = name(destination)?;
    // SAFETY: 两个 CString 在系统调用期间有效，独占改名在目标已存在时原子失败。
    #[cfg(target_vendor = "apple")]
    let rc = unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn publish_new_config(temp: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::PCWSTR,
        Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH},
    };
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>()
    };
    let src = wide(temp);
    let dst = wide(destination);
    // SAFETY: 两个参数均为受控、NUL 结尾的同目录路径，故意不设置 REPLACE_EXISTING。
    unsafe {
        MoveFileExW(
            PCWSTR(src.as_ptr()),
            PCWSTR(dst.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(std::io::Error::other)
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux", windows)))]
fn publish_new_config(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

pub(crate) fn write_config_pretty(
    config_path: &Path,
    before: &serde_json::Value,
    doc: &serde_json::Value,
) -> Result<(), String> {
    write_config_with_lock(config_path, before, doc, |file| {
        fs2::FileExt::try_lock_exclusive(file)
    })
}

fn write_config_with_lock(
    config_path: &Path,
    before: &serde_json::Value,
    doc: &serde_json::Value,
    lock: impl FnOnce(&mut fs::File) -> std::io::Result<()>,
) -> Result<(), String> {
    use std::io::Write;
    const STALE: &str = "STATUSLINE_STALE: 配置已被其他写入修改，拒绝覆盖";
    let serialized = serde_json::to_vec_pretty(doc)
        .map_err(|e| format!("STATUSLINE_SERIALIZE_FAIL: 序列化 statusLine 配置失败: {e}"))?;
    if serialized.len() as u64 > MAX_CONFIG_BYTES || !doc.is_object() {
        return Err("STATUSLINE_WRITE_FAIL: 配置过大或格式无效".into());
    }
    let tree = config_directories(config_path, true)
        .map_err(|e| format!("STATUSLINE_MKDIR_FAIL: 配置目录不可用: {e}"))?;
    let current_tree = || config_directories(config_path, false).is_ok_and(|ids| ids == tree);
    let mut existing = match config_path_id(config_path, false) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && before == &serde_json::json!({}) => {
            Ok(None)
        }
        Err(e) => Err(e),
        Ok(id) => {
            // 路径已存在时禁止 create，避免用户并发删除后又补出空文件。
            let mut open = fs::OpenOptions::new();
            open.read(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                open.custom_flags(
                    windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0,
                );
            }
            let file = open
                .open(config_path)
                .map_err(|e| format!("STATUSLINE_OPEN_FAIL: 打开状态行配置失败: {e}"))?;
            if config_handle_id(&file, false).ok() != Some(id) {
                return Err(STALE.into());
            }
            Ok(Some((file, id)))
        }
    }
    .map_err(|e| format!("STATUSLINE_OPEN_FAIL: 打开状态行配置失败: {e}"))?;
    let current = |id| current_tree() && config_path_id(config_path, false).ok() == Some(id);
    if !current_tree() {
        return Err(STALE.into());
    }
    let temp = config_path.with_extension(format!("{:032x}.tmp", rand::random::<u128>()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode = match &existing {
            Some((file, _)) => file.metadata().map_err(|_| STALE)?.permissions().mode() & 0o777,
            None => 0o600,
        };
        options.mode(mode);
    }
    let mut stage = options
        .open(&temp)
        .map_err(|e| format!("STATUSLINE_WRITE_FAIL: 创建临时配置失败: {e}"))?;
    let stage_id = config_handle_id(&stage, false).map_err(|_| STALE)?;
    let owned = || current_tree() && config_path_id(&temp, false).ok() == Some(stage_id);
    let result = (|| {
        let lock_target = match &mut existing {
            Some((file, _)) => file,
            None => &mut stage,
        };
        lock(lock_target).map_err(|e| format!("STATUSLINE_LOCK_FAIL: 锁定状态行配置失败: {e}"))?;
        if !owned() {
            return Err(STALE.into());
        }
        // Windows 独占字节锁也会拒绝本进程第二个句柄的读取。锁内始终定位原句柄。
        let mut raw = String::new();
        if let Some((file, id)) = &mut existing {
            if !current(*id) {
                return Err(STALE.into());
            }
            raw = read_config_handle(file)?;
            let raw_content = raw.trim_start_matches('\u{feff}');
            if !raw_content.trim().is_empty() && parse_json_strict(raw_content).is_err() {
                return Err("STATUSLINE_PARSE_JSON: 配置含重复键，拒绝覆盖".into());
            }
            if &parse_config(&raw)? != before {
                return Err(STALE.into());
            }
        }
        stage
            .write_all(&serialized)
            .map_err(|e| format!("STATUSLINE_WRITE_FAIL: 写入配置失败: {e}"))?;
        if let Some((file, id)) = &mut existing {
            if read_config_handle(file)? != raw || !owned() || !current(*id) {
                return Err(STALE.into());
            }
            fs::rename(&temp, config_path)
        } else {
            if !owned() {
                return Err(STALE.into());
            }
            publish_new_config(&temp, config_path)
        }
        .map_err(|e| format!("STATUSLINE_RENAME_FAIL: 重命名配置失败: {e}"))
    })();
    if result.is_err() && owned() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod config_write_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agy_r6_t04w_first_lock_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let doc = json!({"theme":"new"});
        let result = write_config_with_lock(&path, &json!({}), &doc, |_| {
            Err(std::io::ErrorKind::WouldBlock.into())
        });
        assert!(result.unwrap_err().starts_with("STATUSLINE_LOCK_FAIL"));
        assert!(!path.exists(), "首次加锁失败不能留下空正式配置");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        write_config_pretty(&path, &json!({}), &doc).unwrap();
        assert_eq!(load_config_json(&path).unwrap(), doc);
    }

    #[test]
    fn agy_r6_t04w_first_competitor() {
        use std::io::Write;
        for replace in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            let user = br#"{"theme":"user-owned"}"#;
            let mut created = false;
            let result =
                write_config_with_lock(&path, &json!({}), &json!({"theme":"new"}), |file| {
                    fs2::FileExt::lock_exclusive(file)?;
                    let mut owner = fs::File::create_new(&path)?;
                    owner.write_all(user)?;
                    drop(owner);
                    if replace {
                        let other = dir.path().join("other");
                        fs::write(&other, user)?;
                        fs::rename(&other, &path)?;
                    }
                    created = true;
                    Ok(())
                });
            assert!(created, "准备首次写入不能预占正式路径");
            assert!(result.is_err(), "不能覆盖竞争者");
            assert_eq!(fs::read(&path).unwrap(), user);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn agy_r6_t04w_locked_handle() {
        use std::{
            io::{Seek, SeekFrom},
            os::unix::fs::PermissionsExt,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let before = json!({"theme":"dark","sharedServer":"attach"});
        let after = json!({"theme":"dark","sharedServer":"auto-start"});
        fs::write(&path, before.to_string()).unwrap();
        let result = write_config_with_lock(&path, &before, &after, |file| {
            fs2::FileExt::lock_exclusive(file)?;
            file.seek(SeekFrom::End(0))?;
            // 用实际文件权限复现同进程二次读取失败，原锁句柄仍可读。
            file.set_permissions(fs::Permissions::from_mode(0o200))?;
            assert_eq!(
                fs::File::open(&path).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
            Ok(())
        });
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        result.expect("锁内必须用原句柄从头读回非空配置");
        assert_eq!(load_config_json(&path).unwrap(), after);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
        assert!(write_config_pretty(&path, &after, &before).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(load_config_json(&path).unwrap(), after);
    }

    #[test]
    fn agy_r6_t04w_wait_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let before = json!({"theme":"dark"});
        let after = json!({"theme":"light"});
        for replacement in [
            "same",
            "changed",
            "hardlink",
            #[cfg(unix)]
            "symlink",
        ] {
            fs::write(&path, before.to_string()).unwrap();
            let sentinel = dir.path().join(format!("other-{replacement}"));
            fs::write(&sentinel, before.to_string()).unwrap();
            let result = write_config_with_lock(&path, &before, &after, |file| {
                // 已打开原文件，轮到本进程取得锁之前，另一个写者替换了文件。
                fs::rename(&path, dir.path().join(format!("old-{replacement}")))?;
                match replacement {
                    "same" => fs::write(&path, before.to_string())?,
                    "changed" => fs::write(&path, b"{}")?,
                    #[cfg(unix)]
                    "symlink" => std::os::unix::fs::symlink(&sentinel, &path)?,
                    _ => fs::hard_link(&sentinel, &path)?,
                }
                fs2::FileExt::lock_exclusive(file)
            });
            assert!(
                result.is_err(),
                "必须拒绝锁等待期间的路径替换 {replacement}"
            );
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                if replacement == "changed" {
                    "{}".into()
                } else {
                    before.to_string()
                }
            );
            assert_eq!(fs::read_to_string(&sentinel).unwrap(), before.to_string());
            fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn agy_r6_t04w_temp_owner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let temp = path.with_extension("tmp");
        let sentinel = dir.path().join("outside");
        fs::write(&sentinel, b"untouched").unwrap();
        fs::hard_link(&sentinel, &temp).unwrap();
        write_config_pretty(&path, &json!({}), &json!({"one":1})).unwrap();
        assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
        assert_eq!(fs::read(&temp).unwrap(), b"untouched");
        fs::remove_file(&temp).unwrap();
        fs::write(&temp, b"user temp").unwrap();
        write_config_pretty(&path, &json!({"one":1}), &json!({"two":2})).unwrap();
        assert_eq!(fs::read(&temp).unwrap(), b"user temp");
        #[cfg(unix)]
        {
            fs::remove_file(&temp).unwrap();
            std::os::unix::fs::symlink(&sentinel, &temp).unwrap();
            write_config_pretty(&path, &json!({"two":2}), &json!({})).unwrap();
            assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
            assert!(temp.symlink_metadata().unwrap().is_symlink());
        }
    }

    #[cfg(unix)]
    #[test]
    fn agy_r6_t04w_reject_links() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let other = dir.path().join("other");
        fs::write(&other, b"{}").unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(write_config_pretty(&path, &json!({}), &json!({"a":1})).is_err());
        assert!(path.symlink_metadata().unwrap().is_symlink());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&other, &path).unwrap();
        assert!(write_config_pretty(&path, &json!({}), &json!({"a":1})).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"{}");
        let gemini = dir.path().join(".gemini");
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &gemini).unwrap();
        let cli = gemini.join("antigravity-cli/settings.json");
        assert!(write_config_pretty(&cli, &json!({}), &json!({"a":1})).is_err());
        assert!(!outside.join("antigravity-cli").exists());
    }

    #[test]
    fn agy_r6_t04w_config_contract() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".gemini/antigravity-cli/settings.json");
        let helper = Path::new("C:/tuvis/bin/tuvis-hook-listener.exe");
        let before = json!({"theme":"dark","sharedServer":"attach"});
        write_config_pretty(&path, &json!({}), &before).unwrap();
        assert!(write_config_pretty(&path, &json!({}), &json!({"theme":"stale"})).is_err());
        assert_eq!(load_config_json(&path).unwrap(), before);
        for bytes in [
            Vec::new(),
            format!("\u{feff}{before}").into_bytes(),
            before.to_string().into_bytes(),
        ] {
            fs::write(&path, &bytes).unwrap();
            let original = load_config_json(&path).unwrap();
            let snap =
                install_statusline_with_writer_snapshot(&path, helper, true, write_config_pretty)
                    .unwrap();
            let (prior, line) = snap.changed.unwrap();
            let mut expected = original.clone();
            expected["statusLine"] = line.clone();
            assert_eq!(load_config_json(&path).unwrap(), expected);
            assert!(restore_statusline_if_unchanged(
                &path,
                &line,
                prior.as_ref(),
                write_config_pretty
            )
            .unwrap());
            assert_eq!(load_config_json(&path).unwrap(), original);
        }
        for bad in [
            vec![b' '; 1024 * 1024 + 1],
            b"{bad".to_vec(),
            b"[]".to_vec(),
            vec![0xff],
        ] {
            fs::write(&path, &bad).unwrap();
            assert!(install_statusline_in_file(&path, helper, true).is_err());
            assert_eq!(fs::read(&path).unwrap(), bad);
        }
        fs::write(&path, before.to_string()).unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        fs2::FileExt::lock_exclusive(&locked).unwrap();
        assert!(write_config_pretty(&path, &before, &json!({"changed":1})).is_err());
        drop(locked);
        assert_eq!(load_config_json(&path).unwrap(), before);
        let custom = br#"{"statusLine":{"command":"custom"},"theme":"keep"}"#;
        fs::write(&path, custom).unwrap();
        assert_eq!(
            install_statusline_in_file(&path, helper, true).unwrap(),
            StatusLineInstallOutcome::SkippedUserCustom
        );
        assert_eq!(fs::read(&path).unwrap(), custom);
        for path_str in ["C:/user name/helper.exe", "C:/用户/helper.exe"] {
            assert!(install_statusline_in_file(&path, Path::new(path_str), true).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn agy_r6_t04w_windows_existing_nonempty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let before = json!({"theme":"dark","sharedServer":"attach"});
        fs::write(&path, before.to_string()).unwrap();
        let helper = Path::new("C:/tuvis/bin/tuvis-hook-listener.exe");
        install_statusline_in_file(&path, helper, true).unwrap();
        assert_eq!(load_config_json(&path).unwrap()["theme"], "dark");
        assert!(uninstall_statusline_in_file(&path, helper).unwrap());
        assert_eq!(load_config_json(&path).unwrap(), before);
    }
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
#[cfg(any(target_os = "macos", windows))]
pub(crate) use views::{competing_owner, live_sample, ViewSample};
pub(crate) use views::{diagnose_live_view, live_view, root_has_conflict, ViewRefusal};
pub use views::{read_view_frames, ViewFrame};
