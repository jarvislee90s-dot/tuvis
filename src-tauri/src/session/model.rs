use serde::{Deserialize, Serialize};

/// AI 编程工具类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AgentType {
    Claude,
    Codex,
    OpenCode,
    OpenClaw,
    Kimi,
    WorkBuddy,
    ZCode,
    Dsh,
    Antigravity,
}

impl AgentType {
    /// 稳定 tool_id 字符串（与 serde lowercase 形态一致）。此前多处以
    /// `format!("{:?}", variant).to_lowercase()` 推导（PR #46 review M4：adapter/mod.rs
    /// 5 处 + hooks.rs 1 处），依赖「变体名小写恰好等于 tool_id」的隐式约定——
    /// 给枚举加自定义 Debug 或重命名变体会全部同时静默错位，且错的是进程匹配/
    /// 宿主判定这类核心链路。match 穷尽使新增变体在编译期强制补映射
    pub fn tool_id(&self) -> &'static str {
        match self {
            AgentType::Claude => "claude",
            AgentType::Codex => "codex",
            AgentType::OpenCode => "opencode",
            AgentType::OpenClaw => "openclaw",
            AgentType::Kimi => "kimi",
            AgentType::WorkBuddy => "workbuddy",
            AgentType::ZCode => "zcode",
            AgentType::Dsh => "dsh",
            AgentType::Antigravity => "antigravity",
        }
    }
}

/// 会话状态（红绿灯五态 + Finished）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Waiting,
    Processing,
    Thinking,
    Compacting,
    Idle,
    Finished,
}

/// 进程形态：CLI 或桌面 APP
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ProcessForm {
    Cli,
    App,
}

/// 跳转终端是否可用：Windows 下 CLI 与 App 均可窗口级聚焦（见 window/win32.rs）；
/// macOS 下 CLI 走 TTY 链路、App 走 activate application（W2）；其他平台不支持
pub fn jump_supported_for(form: ProcessForm) -> bool {
    let _ = form; // 矩阵只取决于平台：CLI 与 App 形态同可用性（App 激活链路 W2）
    if cfg!(windows) {
        return true;
    }
    cfg!(target_os = "macos")
}

/// 回合结束证据（R03-2）：来自宿主既有事实，**不改变监控颜色**。
/// 只有 `Completed` 可作为 D24 自动接力的终态证据；其余一律视为「无法证明自然结束」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnTermination {
    /// 宿主明确报告回合正常完成
    Completed,
    /// 用户主动取消/中止
    Aborted,
    /// 回合失败（错误收尾）
    Failed,
    /// 会话终结（不是回合完成，如 Claude SessionEnd）
    SessionEnded,
    /// 无证据 / 该工具无法区分（保守默认）
    #[default]
    Unknown,
}

/// 一次 AI 编程工具的运行实例
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub agent_type: AgentType,
    pub project_name: String,
    pub project_path: String,
    pub title: Option<String>,
    pub git_branch: Option<String>,
    pub github_url: Option<String>,
    pub status: SessionStatus,
    /// 回合结束证据（内部决策证据，**不进 /sessions 契约**；反序列化取 `Unknown`）。
    /// 监控颜色语义不受本字段影响，只服务自动接力的「是否可证明自然结束」判据。
    #[serde(skip)]
    pub turn_termination: TurnTermination,
    pub last_message: Option<String>,
    pub last_message_role: Option<String>,
    /// lastMessage 是否为「子 agent 回报」触发（观察台 §四 提醒开关的判定信号；
    /// claude 判据层同源打标——teammate-message / task-notification，其余工具
    /// 恒 false = 「未区分」如实申报，spec §四.4）
    pub last_message_subagent_report: bool,
    /// 「本次状态由子 agent 活动引发」打标（终审发现 C / 决策 4）：活跃子 agent 在场
    /// ∧ 最新 hook 事件 ∈ PostToolUse 族 ∧ 事件年龄 < 30s TTL。后端判定、前端只消费
    /// 布尔、永不匹配文案；红/等待语义不受影响（前端对红边不节流不静默）
    pub flap_from_subagent_activity: bool,
    pub last_activity_at: String,
    pub pid: u32,
    pub cpu_usage: f32,
    pub active_subagent_count: usize,
    /// 进程形态（CLI / 桌面 APP）
    pub form: ProcessForm,
    /// 是否支持跳转（CLI=TTY 链路，App=APP 激活）
    pub jump_supported: bool,
    /// 未读标记（W4）：true = 绿色已完成且用户未查看的持久未读卡（APP 类专用）
    pub unread: bool,
    /// 未读池里的首次转绿时间（epoch ms）。与 last_activity_at 的业务活动时间分离：
    /// 前端首见未读卡的新鲜度必须用它判断，不能用旧业务活动时间误杀补偿通知。
    #[serde(default)]
    pub unread_turned_green_at_ms: Option<i64>,
    /// DSH 实例归属（H04，仅 DSH 用）：卡片归属的稳定实例 ID
    /// （`instances::instance_id_for` 派生；多宿主/多实例时同名会话不串，
    /// 缓存身份不得只以原生 sessionId 去重——§3.1）。其他工具恒 None；
    /// 归属不可证（web 宿主 argv 无 home，H02）时为 None，不猜。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsh_instance_id: Option<String>,
    /// DSH 会话头判定的子 Agent 状态；未知或非 DSH 时不提供。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsh_subagent: Option<bool>,
    /// 未决交互对象 ID（如 Antigravity 的审批/确认对象）；同红灯下新对象必须重新提醒。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_object_id: Option<String>,
    /// 状态不确定标记（如 Mac App 无法排除计划待审）；true 时前端禁止发完成声音/系统通知。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_uncertain: Option<bool>,
    /// 判态原因短代码（诊断/日志用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
}

/// 全部会话的聚合响应
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionsResponse {
    pub sessions: Vec<Session>,
    pub total_count: usize,
    pub waiting_count: usize,
}

/// JSONL 消息解析结构（Claude / Codex 共用）
#[derive(Debug, Deserialize)]
pub(crate) struct JsonlMessage {
    #[serde(rename = "sessionId")]
    pub session_id: Option<String>,
    #[serde(rename = "gitBranch")]
    pub git_branch: Option<String>,
    pub cwd: Option<String>,
    pub timestamp: Option<String>,
    #[serde(rename = "type")]
    pub msg_type: Option<String>,
    pub subtype: Option<String>,
    #[serde(rename = "isCompactSummary")]
    pub is_compact_summary: Option<bool>,
    pub message: Option<MessageContent>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct MessageContent {
    pub role: Option<String>,
    pub content: Option<serde_json::Value>,
}

#[cfg(test)]
mod jump_tests {
    use super::*;

    #[test]
    fn jump_supported_matches_platform_matrix() {
        // Windows：CLI 与 App 均可窗口级聚焦；macOS：CLI 走 TTY、App 走 APP 激活（W2）；
        // 其他平台：不支持。两平台结果一致（均支持），故合并断言
        let expected = cfg!(windows) || cfg!(target_os = "macos");
        assert_eq!(jump_supported_for(ProcessForm::Cli), expected);
        assert_eq!(jump_supported_for(ProcessForm::App), expected);
    }

    /// T4 F2b wire 契约：打标字段按 rename_all = camelCase 序列化为
    /// `flapFromSubagentActivity`——前端（桌面 useNotification / 移动 Board）按此键消费，
    /// snake_case 会静默 undefined（先例：watcher TransitionEvent 评审 Important 1）
    #[test]
    fn flap_tag_serializes_camel_case() {
        let s = Session {
            id: "s1".into(),
            agent_type: AgentType::Claude,
            project_name: "p".into(),
            project_path: "/p".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Processing,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: true,
            last_activity_at: String::new(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 1,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: Some(42),
            dsh_instance_id: None,
            dsh_subagent: None,
            pending_object_id: None,
            status_uncertain: None,
            status_reason: None,
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(
            v["flapFromSubagentActivity"], true,
            "wire 键必须为 camelCase 的 flapFromSubagentActivity"
        );
        assert_eq!(
            v["unreadTurnedGreenAtMs"], 42,
            "未读转绿时间必须按 camelCase 下发，前端通知用它判断新鲜度"
        );
        assert!(
            v.get("flap_from_subagent_activity").is_none(),
            "不得出现 snake_case 键（前端契约 camelCase）"
        );
    }

    /// H04 wire 契约：`dsh_instance_id` 仅 DSH 用——None 时**整个键缺席**
    /// （老工具 JSON 逐字不变，老路径零影响）；Some 时按 camelCase 下发。
    #[test]
    fn dsh_instance_id_serializes_only_when_present() {
        let mut s = Session {
            turn_termination: crate::session::TurnTermination::Unknown,

            id: "s1".into(),
            agent_type: AgentType::Dsh,
            project_name: "p".into(),
            project_path: "/p".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::App,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
            pending_object_id: None,
            status_uncertain: None,
            status_reason: None,
        };
        let v = serde_json::to_value(&s).unwrap();
        assert!(
            v.get("dshInstanceId").is_none(),
            "None 时键必须缺席（老工具 JSON 不变）"
        );
        s.dsh_instance_id = Some("instance-abc".into());
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(
            v["dshInstanceId"], "instance-abc",
            "Some 时按 camelCase 下发，前端缓存身份消费"
        );
    }

    /// P2 任务 6 wire 契约：Antigravity 三个可选状态字段在 None 时缺席（兼容老 8 工具），
    /// 在 Some 时按 camelCase 序列化。
    #[test]
    fn agy_p2_session_fields_serialize_camel_case_only_when_present() {
        let mut s = Session {
            turn_termination: crate::session::TurnTermination::Unknown,
            id: "agy:cli:1:c1".into(),
            agent_type: AgentType::Antigravity,
            project_name: "p".into(),
            project_path: "/p".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Waiting,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
            pending_object_id: None,
            status_uncertain: None,
            status_reason: None,
        };
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("pendingObjectId").is_none());
        assert!(v.get("statusUncertain").is_none());
        assert!(v.get("statusReason").is_none());

        s.pending_object_id = Some("obj-1".into());
        s.status_uncertain = Some(true);
        s.status_reason = Some("app_stop_uncertain_plan_review".into());
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["pendingObjectId"], "obj-1");
        assert_eq!(v["statusUncertain"], true);
        assert_eq!(v["statusReason"], "app_stop_uncertain_plan_review");
    }
}
