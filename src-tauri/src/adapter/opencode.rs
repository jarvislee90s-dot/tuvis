// OpenCode adapter — 进程发现与逐窗身份，双端不从默认 SQLite 推测会话归属。

use super::*;
use crate::monitor;

pub struct OpenCodeAdapter;

impl AgentAdapter for OpenCodeAdapter {
    fn name(&self) -> &'static str {
        "OpenCode"
    }
    fn agent_type(&self) -> AgentType {
        AgentType::OpenCode
    }
    fn process_names(&self) -> &'static [&'static str] {
        &["opencode"]
    }

    fn find_processes(&self, system: &System) -> Vec<AgentProcess> {
        monitor::process::find_opencode_processes(system)
    }

    fn find_sessions(&self, processes: &[AgentProcess]) -> Vec<Session> {
        monitor::opencode_parser::get_opencode_sessions(processes)
    }

    fn base_dir(&self) -> std::path::PathBuf {
        dirs::home_dir()
            .unwrap_or_default()
            .join(".config")
            .join("opencode")
    }

    fn hook_supported(&self) -> bool {
        false
    }

    fn mcp_format(&self) -> McpFormat {
        McpFormat::Jsonc
    }
    fn mcp_config_path(&self) -> Option<std::path::PathBuf> {
        Some(self.base_dir().join("opencode.json"))
    }
    fn mcp_json_section(&self) -> &'static [&'static str] {
        // OpenCode 的 MCP 段为顶层 "mcp"（jsonc::upsert_entry 的既有写入段，
        // 显式声明与读取链路同源；此前读取靠探测链兜底命中）
        &["mcp"]
    }

    fn skill_dirs(&self) -> Vec<std::path::PathBuf> {
        vec![self.base_dir().join("skills")]
    }

    fn subagent_dir(&self) -> Option<std::path::PathBuf> {
        Some(self.base_dir().join("agents"))
    }

    fn plugin_dirs(&self) -> Vec<std::path::PathBuf> {
        vec![self.base_dir().join("plugins")]
    }
    fn plugin_config_paths(&self) -> Vec<std::path::PathBuf> {
        vec![self.base_dir().join("opencode.json")]
    }
}

/// 原窗摘要的只读证据。消息投影可以丢弃状态记录，投影为空不证明原生页为空。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OpenCodeSummaryState {
    #[default]
    Unknown,
    Empty,
    NoText,
    Text,
}

impl OpenCodeSummaryState {
    /// 暂时读不到原窗时只能保留已核验的正文，不能续期旧的空页。
    #[cfg(any(windows, target_os = "macos", test))]
    pub(crate) fn retained(self) -> Self {
        match self {
            Self::Text => Self::Text,
            _ => Self::Unknown,
        }
    }
}

/// 仅在复制前帧、冻结新帧时核验。旧帧的序列化仍是不可变快照。
#[derive(Clone, Debug)]
pub(crate) struct OpenCodeDisplayLease(pub(crate) std::sync::Weak<()>);

impl PartialEq for OpenCodeDisplayLease {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}
impl Eq for OpenCodeDisplayLease {}

/// 与扫描行同批冻结。identity 沿用原生 RouteKey 的窗口键，不含 SID。
/// SID 改变时窗口保持，通知、隐藏与动作的作用域必须同时包含这两个字段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodeWindow {
    pub identity: String,
    pub pid: u32,
    pub process_creation: u64,
    pub boot: String,
    pub session_id: String,
    pub directory: Option<String>,
    pub revision: u64,
    pub runtime_state_known: bool,
    pub summary_state: OpenCodeSummaryState,
    pub(crate) display_lease: Option<OpenCodeDisplayLease>,
}

impl OpenCodeWindow {
    /// 缓存持有唯一强引用。明确拒读、来源替换或有界淘汰后，只保留原窗事实。
    pub(crate) fn clear_revoked_display(&mut self, row: &mut Session) {
        if self
            .display_lease
            .as_ref()
            .is_none_or(|lease| lease.0.strong_count() != 0)
        {
            return;
        }
        self.display_lease = None;
        self.summary_state = OpenCodeSummaryState::Unknown;
        self.runtime_state_known = false;
        row.title = None;
        row.last_message = None;
        row.last_message_role = None;
        row.last_activity_at.clear();
        row.project_name = std::path::Path::new(&row.project_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        row.status = crate::session::SessionStatus::Idle;
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl OpenCodeWindow {
    pub fn opened(&self) -> monitor::opencode_observation::WindowsOpened {
        monitor::opencode_observation::WindowsOpened {
            session_id: self.session_id.clone(),
            directory: self.directory.clone(),
            identity: self.identity.clone(),
            pid: self.pid,
            process_creation: self.process_creation,
            boot: Some(self.boot.clone()),
        }
    }
}

/// 只随一次 walk / 发布的 Arc 存续。失联内容单独存放，不参与动作查找、活跃数和通知。
#[derive(Clone, Debug, Default)]
pub struct OpenCodeWindows {
    pub unstable: bool,
    /// 已按展示可见性裁剪，不能证明原生写入时的窗口唯一性。
    pub active: Vec<OpenCodeWindow>,
    pub disconnected: Vec<(OpenCodeWindow, Session)>,
}

impl OpenCodeWindows {
    pub fn for_session(&self, row: &Session) -> Option<&OpenCodeWindow> {
        if row.agent_type != AgentType::OpenCode {
            return None;
        }
        self.active
            .iter()
            .find(|w| w.pid == row.pid && w.session_id == row.id)
    }

    /// 提交段可能过滤了隐藏卡。发布时只带仍在场的身份，不得在下游补回隐藏行。
    pub(super) fn finalize(&mut self, data: &mut SessionsResponse, version: u64) {
        self.active.retain_mut(|w| {
            let Some(row) = data.sessions.iter_mut().find(|row| {
                row.agent_type == AgentType::OpenCode && row.pid == w.pid && row.id == w.session_id
            }) else {
                return false;
            };
            // 合并元数据后仍可能发生拒读。只在冻结前核验弱引用，不在 LAST 下回查来源。
            w.clear_revoked_display(row);
            w.revision = version;
            true
        });
        for (window, row) in &mut self.disconnected {
            window.clear_revoked_display(row);
            window.revision = version;
        }
    }
}

/// DSH 与其它工具保留原键。此键只作本地状态记账，不改 Session.id。
pub(crate) fn window_session_key(identity: &str, sid: &str) -> String {
    format!("opencode\u{1f}{identity}\u{1f}{sid}")
}

/// 原 SID 和窗口身份均匹配才接受逐窗暂离。无身份的旧请求只能作用于原有裸行。
pub(crate) fn dismissal_scope(
    sid: &str,
    requested: Option<&str>,
    status: &str,
    windows: &OpenCodeWindows,
    sessions: &[Session],
) -> Option<String> {
    match requested {
        Some(identity) => sessions.iter().find_map(|row| {
            let w = windows.for_session(row)?;
            (w.identity == identity
                && w.session_id == sid
                && super::effective_status(row, windows).eq_ignore_ascii_case(status))
            .then(|| window_session_key(&w.identity, sid))
        }),
        None => sessions
            .iter()
            .any(|row| {
                row.agent_type == AgentType::OpenCode
                    && row.id == sid
                    && windows.for_session(row).is_none()
            })
            .then(|| sid.to_owned()),
    }
}
