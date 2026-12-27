use crate::session::ProcessForm;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ViewQuery {
    pub expected_host_id: String,
    pub session_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReceiptQuery {
    pub expected_host_id: String,
    pub session_id: String,
    pub action_id: String,
}
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum ConfirmKind {
    /// 已在原会话观察到该消息（observed 动作的人工确认）。
    Observed,
    /// 原会话未观察到该消息（unknown 动作的异常处理路径，不标为已送达）。
    NotObserved,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ConfirmRequest {
    pub expected_host_id: String,
    pub session_id: String,
    pub action_id: String,
    #[serde(default)]
    pub kind: Option<ConfirmKind>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ControlView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_scope: Option<String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub operation_status: OperationStatus,
    pub host_id: String,
    pub session_id: String,
    pub form: ProcessForm,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbox: Option<OutboxView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steer_path: Option<&'static str>,
    pub phase: &'static str,
    pub allowed: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_tool_file: Option<crate::services::antigravity_control::approval_pending::FileReview>,
    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_tool_remaining_ms: Option<u64>,
    #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_tool_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// 手机发送资格九态（诊断与界面原因展示；不代替 binding、allowed 或 POST 最终校验）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_state: Option<SendState>,
    /// 控制面三级阅读中的第三级 `verified_live_target`（由 `/view` 在控制复核通过后返回）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_level: Option<&'static str>,
}

pub(crate) use crate::services::antigravity_control::evidence::operations::{
    OperationDecision, SendState,
};
pub(crate) type OperationStatus = std::collections::BTreeMap<&'static str, OperationDecision>;

impl ControlView {
    pub(crate) fn readonly(host: &str, sid: &str, form: ProcessForm) -> Self {
        Self {
            check_scope: None,
            draft_scope: None,
            operation_status: Default::default(),
            host_id: host.into(),
            session_id: sid.into(),
            form,
            binding: None,
            view_id: None,
            outbox: None,
            turn: None,
            steer_path: None,
            phase: "unknown",
            allowed: vec![],
            current_mode: None,
            modes: None,
            mode_revision: None,
            pending: None,
            #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
            pre_tool_file: None,
            #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
            pre_tool_remaining_ms: None,
            #[cfg(all(debug_assertions, any(target_os = "macos", windows)))]
            pre_tool_reason: None,
            reason: Some("antigravity_read_only"),
            send_state: None,
            read_level: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Question {
    pub id: String,
    pub label: String,
    pub values: Vec<String>,
    pub multiple: bool,
    pub required: bool,
    pub allow_text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_skip: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Pending {
    pub id: String,
    pub revision: String,
    pub turn: String,
    #[serde(rename = "type")]
    pub r#type: String,
    pub choices: Vec<String>,
    pub summary: String,
    pub questions: Vec<Question>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_full_content: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_text: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Receipt {
    pub host_id: String,
    pub session_id: String,
    pub action_id: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_attachment: Option<usize>,
    /// 用户已在原会话人工核对确认（R3 Task 14）；不冒充官方回执。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual_confirmed: bool,
    /// 用户已核对原会话未出现该消息（unknown 异常处理）；原动作保持未知且不重发。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual_not_observed: bool,
    /// 已登记拒绝的白名单短码（WP3 Task 08）；内部标记（awaitingSubmit / 人工确认原因 / 附件标记）绝不投影。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Answer {
    pub question_id: String,
    pub values: Vec<String>,
    pub free_text: Option<String>,
    pub skip: Option<bool>,
}

// 每种操作独立反序列化，禁止把其他动作的额外字段带入执行端。
macro_rules! requests {
 ($($kind:ident { $($field:ident : $ty:ty),* }),*) => {
 #[derive(Deserialize)]
 #[serde(tag="kind",rename_all="camelCase",rename_all_fields="camelCase",deny_unknown_fields)]
 pub(crate) enum ActionRequest {
 $($kind { expected_host_id:String,session_id:String,binding:String,action_id:String,$($field:$ty),* }),*
 }
 impl ActionRequest {
 pub(super) fn identity(&self)->(&str,&str,&str,&str){
 match self {$(Self::$kind{expected_host_id,session_id,binding,action_id,..}=>(expected_host_id,session_id,binding,action_id)),*}
 }
 }
 };
}
requests! {
 Send{text:String,object_ids:Vec<String>,queue_only:Option<bool>},
 Approve{turn:String,id:String,revision:String}, Reject{turn:String,id:String,revision:String},
 Answer{turn:String,id:String,revision:String,answers:Vec<Answer>},
 Mode{revision:String,value:String},
 AcceptPlan{turn:String,id:String,revision:String,feedback:Option<String>},
 ReturnPlan{turn:String,id:String,revision:String,feedback:Option<String>},
 Stop{turn:String},Steer{turn:String,item_id:String,revision:String,path:String}
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueueRow {
    pub item_id: String,
    pub summary: String,
    pub editable: bool,
    #[serde(default)]
    pub recoverable: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutboxView {
    pub host_id: String,
    pub session_id: String,
    pub revision: String,
    pub paused: bool,
    pub waiting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub items: Vec<QueueRow>,
    #[serde(default)]
    pub can_resume: bool,
    #[serde(default)]
    pub release_only: bool,
    #[serde(default)]
    pub view_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<ReturnedDraft>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReturnedDraft {
    pub text: String,
    pub object_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct QueueEdit {
    pub expected_host_id: String,
    pub session_id: String,
    pub action_id: String,
    pub binding: String,
    pub revision: String,
    pub kind: EditKind,
    pub item_id: Option<String>,
}
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub(super) enum EditKind {
    Pause,
    Resume,
    Retract,
    TakeBack,
    Recover,
    Discard,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OutboxQuery {
    pub expected_host_id: String,
    pub session_id: String,
    pub cursor: Option<String>,
    pub action_id: Option<String>,
}
