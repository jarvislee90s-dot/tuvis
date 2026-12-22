//! App 原实例直发资格与受控内部契约（Task 21）。
//!
//! 区分 N4 隔离实效与生产 `Proof`：
//! - 官方 Sidecar `agentapi send-message --as-user` 当前实测回执仅含 `recipientId`，无独立动作 ID；
//! - `transcript.jsonl` 可能夹杂 `SYSTEM_MESSAGE`，且摘要可能滞后；
//! - 因此在缺少独立动作关联、同文竞争与生效前状态约束时，生产环境默认不提供 `AppPort`，
//!   绝不自动安装或运行 Sidecar，绝不从 HTTP 或设置选择模拟器。

use super::{
    admit,
    evidence::Proof,
    peer::ProcessKey,
    receipt::{self, Outcome},
    Operation,
};
use crate::{
    database::dao::antigravity_control as ledger, monitor::hook_listener::session_id_allowed,
    session::ProcessForm,
};

/// App 形态当前仅达到 N4 隔离实效，尚未满足完整生产 Proof（无独立动作 ID）。
#[allow(dead_code)]
pub(crate) const APP_N4_HAS_PER_ACTION_ID: bool = false;

/// App 原实例直发资格判断，同时受 `admit(ProcessForm::App, Operation::Send, ...)` 上限约束。
pub(crate) fn app_can_send(original: bool, supported: bool, idle: bool, proof: &Proof) -> bool {
    admit(
        ProcessForm::App,
        Operation::Send,
        original && supported,
        idle && proof.permits(),
    )
}

/// 仅官方页面可用、会话标题一致、CLI 可加载 ID 或只有可读 transcript 均不足以写入。
#[cfg(test)]
pub(crate) fn is_original_app_candidate(
    _has_official_page: bool,
    _same_title: bool,
    _cli_has_id: bool,
    _readable_transcript: bool,
    original_app_verified: bool,
) -> bool {
    original_app_verified
}

/// App 专用目标绑定，独立于 CLI `LaunchJob` / `Target`。
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct AppTarget {
    pub app: ProcessKey,
    pub service: ProcessKey,
    pub workspace: [u8; 32],
    pub workspace_uri: String,
    pub root_conversation_id: String,
    pub project_id: String,
    pub host: String,
    pub device: String,
    pub pairing: u64,
    pub listener: u64,
    pub settings: u64,
    pub turn: String,
    pub order: u64,
}

impl AppTarget {
    fn hex_workspace(&self) -> String {
        self.workspace.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// 使用 `"app"` 域计算 scope_key，严格与 CLI `"cli"` 隔离。
    pub(crate) fn scope_key(&self) -> String {
        let service = format!("{}:{}", self.service.pid, self.service.born);
        ledger::scope_key(
            &self.host,
            "app",
            &self.hex_workspace(),
            &service,
            &self.root_conversation_id,
        )
    }

    /// 稳定物理 `view_id`：由原 App 主进程 + 原语言服务双重出生、工作区、原会话与配对身份算出，
    /// 与短期 `listener`、`settings`、`turn`、`order` 解耦。
    pub(crate) fn view_id(&self) -> String {
        let scope = self.scope_key();
        ledger::digest(
            "app-view",
            &[
                &self.device,
                &self.host,
                &self.pairing.to_string(),
                &scope,
                &self.app.pid.to_string(),
                &self.app.born.to_string(),
                &self.service.pid.to_string(),
                &self.service.born.to_string(),
                &self.hex_workspace(),
                &self.root_conversation_id,
                &self.project_id,
                &self.workspace_uri,
            ],
        )
    }

    /// 生成 App 发送请求的 `(scope, view, fingerprint)`，不与 CLI 共享。
    #[allow(dead_code)]
    pub(crate) fn binding(&self, body: &str) -> (String, String, String) {
        let scope = self.scope_key();
        let view = self.view_id();
        let payload = ledger::digest(
            "app-text",
            &[body, "direct", &self.turn, &self.order.to_string()],
        );
        let fingerprint = ledger::request_fingerprint(
            &self.device,
            &self.host,
            &scope,
            &view,
            "send",
            &payload,
            &[],
        );
        (scope, view, fingerprint)
    }

    /// 核对 `workspace_uri` 与卡片 `project_path` 是否一致（规范化尾部 `/`）。
    pub(crate) fn workspace_matches(&self, card_project_path: &str) -> bool {
        fn norm(s: &str) -> &str {
            let trimmed = s.trim_end_matches('/');
            if trimmed.is_empty() && !s.is_empty() {
                "/"
            } else {
                trimmed
            }
        }
        let Some(uri_path) = self.workspace_uri.strip_prefix("file://") else {
            return false;
        };
        !card_project_path.is_empty() && norm(uri_path) == norm(card_project_path)
    }

    /// 核销时允许同实例后续回合推进，不能倒退、不能换进程/工作区/会话/配对。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn follows(&self, current: &AppTarget) -> bool {
        if current.order <= self.order {
            return current == self;
        }
        let mut advanced = self.clone();
        advanced.order = current.order;
        advanced.turn = current.turn.clone();
        &advanced == current
    }
}

/// 传递给 `AppPort` 的一次性受控票据。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct AppTicket {
    pub target: AppTarget,
    pub session: String,
    pub action: String,
    pub scope: String,
    pub view: String,
}

/// 兔维斯内部受控 App 适配器。生产环境默认无实现，严禁从 HTTP 或设置选择模拟器。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) trait AppPort: Send + Sync {
    fn submit(&self, ticket: &AppTicket, text: &str) -> Outcome;
}

/// 生产环境默认无 `AppPort` 实现。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn production_app_port() -> Option<&'static dyn AppPort> {
    None
}

/// 固定构造官方 Sidecar `agentapi send-message --as-user <recipient_id> <text>` 参数。
/// 拒绝空文本、纯空白、含 `\0`、非法或 `-` 开头的 `recipient_id`，绝不省略 `--as-user`。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn agentapi_send_args(recipient_id: &str, text: &str) -> Option<Vec<String>> {
    if !session_id_allowed(recipient_id)
        || recipient_id.starts_with('-')
        || text.trim().is_empty()
        || text.contains('\0')
    {
        return None;
    }
    Some(vec![
        "send-message".into(),
        "--as-user".into(),
        recipient_id.into(),
        text.into(),
    ])
}

/// 仅用于合成适配器。脱敏记录只保留字段集合，未保留原始层级。
/// 固定结构拒绝重复键、未知字段、正文嵌套和多个工作区，不递归搜寻身份。
#[cfg(test)]
pub(crate) fn verify_metadata(raw: &[u8], target: &AppTarget, original: &AppTarget) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        response: Response,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Response {
        conversation_metadata: Metadata,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Metadata {
        root_conversation_id: String,
        project_id: String,
        workspace_uris: [String; 1],
    }
    if raw.len() >= 524288
        || !original.follows(target)
        || !session_id_allowed(&original.host)
        || !session_id_allowed(&original.turn)
        || !session_id_allowed(&target.turn)
        || original.order == 0
        || (target.order > original.order && target.turn == original.turn)
        || target.app.pid == 0
        || target.service.pid == 0
        || target.app.pid == target.service.pid
        || target.app.born == 0
        || target.service.born == 0
        || target.workspace == [0; 32]
        || !session_id_allowed(&target.root_conversation_id)
        || target.root_conversation_id.starts_with('-')
        || !session_id_allowed(&target.project_id)
        || target.host.trim().is_empty()
        || !target.workspace_uri.starts_with("file:///")
        || target.workspace_uri.len() > 4096
        || target.workspace_uri.chars().any(char::is_control)
    {
        return false;
    }
    let Ok(envelope) = serde_json::from_slice::<Envelope>(raw) else {
        return false;
    };
    // serde 的结构体也可从位置数组反序列化，合成契约只允许具名对象。
    if !serde_json::from_slice::<serde_json::Value>(raw)
        .is_ok_and(|value| value["response"]["conversationMetadata"].is_object())
    {
        return false;
    }
    let meta = envelope.response.conversation_metadata;
    meta.root_conversation_id == target.root_conversation_id
        && meta.project_id == target.project_id
        && meta.workspace_uris[0] == target.workspace_uri
}

/// 判定 App 发送结果：显式拒绝仅凭回显 `recipientId` 或仅凭同文核销。
/// 只有已尝试、同目标且具备独立正式关联 `Link` 时才返回 `Outcome::Applied`。
#[allow(dead_code)]
pub(crate) fn classify_app_send_result(
    attempted: bool,
    _recipient_echo_matches: bool,
    _same_text_only: bool,
    same_target: bool,
    correlated_link: Option<&receipt::Link>,
) -> Outcome {
    if !attempted {
        return Outcome::NotSent;
    }
    if same_target && correlated_link.is_some() {
        Outcome::Applied
    } else {
        Outcome::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::antigravity_control::{
        evidence::Proof, peer::ProcessKey, receipt::Outcome,
    };

    fn sample_target() -> AppTarget {
        AppTarget {
            app: ProcessKey {
                pid: 100,
                born: 1000,
            },
            service: ProcessKey {
                pid: 200,
                born: 1001,
            },
            workspace: [7; 32],
            workspace_uri: "file:///project".into(),
            root_conversation_id: "root-conv-1".into(),
            project_id: "proj-1".into(),
            host: "host-a".into(),
            device: "dev-a".into(),
            pairing: 1,
            listener: 1,
            settings: 1,
            turn: "turn-1".into(),
            order: 1002,
        }
    }

    #[test]
    fn agy_p4_t21_app_limits() {
        let p = Proof::for_test(true, true, true, true, true);
        assert!(!app_can_send(false, true, true, &p));
        assert!(!app_can_send(true, false, true, &p));
        assert!(!app_can_send(true, true, false, &p));
        assert!(app_can_send(true, true, true, &p));
    }

    #[test]
    fn agy_p4_t21_rejects_unverified_proof_and_copies() {
        for p in [
            Proof::for_test(false, true, true, true, true),
            Proof::for_test(true, false, true, true, true),
            Proof::for_test(true, true, false, true, true),
            Proof::for_test(true, true, true, false, true),
            Proof::for_test(true, true, true, true, false),
        ] {
            assert!(!app_can_send(true, true, true, &p));
        }

        // 官方页面、同标题、CLI 可加载 ID、可读 transcript 单独或组合均不足以写入
        assert!(!is_original_app_candidate(true, false, false, false, false));
        assert!(!is_original_app_candidate(false, true, false, false, false));
        assert!(!is_original_app_candidate(false, false, true, false, false));
        assert!(!is_original_app_candidate(false, false, false, true, false));
        assert!(!is_original_app_candidate(true, true, true, true, false));
        assert!(is_original_app_candidate(false, false, false, false, true));
    }

    #[test]
    fn agy_p4_t21_agentapi_send_args_fixed_as_user() {
        assert_eq!(
            agentapi_send_args("conv-abc_123", "hello"),
            Some(vec![
                "send-message".to_string(),
                "--as-user".to_string(),
                "conv-abc_123".to_string(),
                "hello".to_string(),
            ])
        );
        // 拒绝空文本、纯空白、含 NUL、非法或 '-' 开头的 recipient_id
        assert_eq!(agentapi_send_args("conv-1", ""), None);
        assert_eq!(agentapi_send_args("conv-1", "   \n\t "), None);
        assert_eq!(agentapi_send_args("conv-1", "hi\0there"), None);
        assert_eq!(agentapi_send_args("-evil", "hello"), None);
        assert_eq!(agentapi_send_args("", "hello"), None);
        assert_eq!(agentapi_send_args("../escape", "hello"), None);
        assert_eq!(agentapi_send_args("conv with space", "hello"), None);
    }

    #[test]
    fn agy_p4_t21_app_scope_and_view_isolated_from_cli() {
        use crate::database::dao::antigravity_control as ledger;
        let t = sample_target();
        let hex_ws = t
            .workspace
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let svc = format!("{}:{}", t.service.pid, t.service.born);
        let cli_scope = ledger::scope_key(&t.host, "cli", &hex_ws, &svc, &t.root_conversation_id);
        let app_scope = t.scope_key();
        assert_ne!(app_scope, cli_scope);

        // listener / settings / turn 变化不改变物理 view_id
        let mut t2 = t.clone();
        t2.listener += 1;
        t2.settings += 1;
        t2.turn = "turn-2".into();
        t2.order += 1;
        assert_eq!(t.view_id(), t2.view_id());

        // App 主进程出生时间变化必须改变 view_id
        let mut t_app_born = t.clone();
        t_app_born.app.born += 1;
        assert_ne!(t.view_id(), t_app_born.view_id());

        // 语言服务出生时间变化必须改变 view_id
        let mut t_svc_born = t.clone();
        t_svc_born.service.born += 1;
        assert_ne!(t.view_id(), t_svc_born.view_id());

        // 工作区 / 会话 / 配对变化必须改变 view_id
        let mut t_ws = t.clone();
        t_ws.workspace[0] ^= 1;
        assert_ne!(t.view_id(), t_ws.view_id());

        let mut t_root = t.clone();
        t_root.root_conversation_id = "root-conv-2".into();
        assert_ne!(t.view_id(), t_root.view_id());

        let mut t_pair = t.clone();
        t_pair.pairing += 1;
        assert_ne!(t.view_id(), t_pair.view_id());
    }

    #[test]
    fn agy_p4_t21_rejects_recipient_echo_or_same_text_without_link() {
        use crate::services::antigravity_control::receipt::Link;
        // 仅回显 recipientId 不核销
        assert_eq!(
            classify_app_send_result(true, true, false, true, None),
            Outcome::Unknown
        );
        // 仅同文不核销
        assert_eq!(
            classify_app_send_result(true, false, true, true, None),
            Outcome::Unknown
        );
        // 回显 + 同文但无独立关联仍不核销
        assert_eq!(
            classify_app_send_result(true, true, true, true, None),
            Outcome::Unknown
        );
        // 有独立关联且同目标才 Applied
        let link = Link {
            owner: "owner".into(),
            reference: "ref".into(),
            index: 1,
            row_digest: "digest".into(),
        };
        assert_eq!(
            classify_app_send_result(true, true, true, true, Some(&link)),
            Outcome::Applied
        );
        // 目标不匹配即使有关联也 Unknown
        assert_eq!(
            classify_app_send_result(true, true, true, false, Some(&link)),
            Outcome::Unknown
        );
        // 未尝试则 NotSent
        assert_eq!(
            classify_app_send_result(false, false, false, true, None),
            Outcome::NotSent
        );
    }

    #[test]
    fn agy_p4_t21_production_has_no_app_port() {
        assert!(production_app_port().is_none());
    }
}
