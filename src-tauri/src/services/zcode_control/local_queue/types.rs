use super::super::command::PreparedSend;
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueueActor {
    pub device_id: String,
    pub device_name: String,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueuedAttachment {
    pub name: String,
    pub path: String,
    pub is_image: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueueDraft {
    pub text: String,
    pub attachments: Vec<QueuedAttachment>,
}
pub(crate) struct EnqueueCommand {
    pub request_id: String,
    pub actor: QueueActor,
    pub session_id: String,
    pub workspace_path: String,
    pub workspace_identity: Option<String>,
    pub draft: QueueDraft,
    pub prepared: PreparedSend,
    pub edited_from: Option<String>,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnqueueReceipt {
    pub item_id: String,
    pub item_version: u64,
    pub queue_version: u64,
    pub position: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueueItemState {
    Queued,
    Dispatching,
    Accepted,
    Unknown,
    Failed,
    Cancelled,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalQueueItemView {
    pub item_id: String,
    pub item_version: u64,
    pub state: QueueItemState,
    pub position: u32,
    pub text_preview: String,
    pub has_attachments: bool,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditSnapshotRef {
    pub request_id: String,
    pub item_id: String,
    pub expires_at_ms: i64,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalQueueView {
    pub session_id: String,
    pub version: u64,
    pub auto_drain: bool,
    pub pause_reason: Option<String>,
    pub items: Vec<LocalQueueItemView>,
    pub recoverable_edits: Vec<EditSnapshotRef>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ItemCommand {
    pub request_id: String,
    pub item_id: String,
    pub expected_version: u64,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditResult {
    pub request_id: String,
    pub item_id: String,
    pub draft: QueueDraft,
    pub expires_at_ms: i64,
}

pub(crate) struct DispatchClaim {
    pub item_id: String,
    pub ctx: super::super::types::ActionContext,
    pub target: super::super::types::BoundTarget,
    pub prepared: PreparedSend,
}

pub(crate) struct RecoveryClaim {
    pub dispatch: DispatchClaim,
    /// 保留原停止动作供恢复核对；恢复路径不据此自动解除人工确认。
    #[allow(dead_code)]
    pub stop_action_id: Option<String>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PriorityCommand {
    pub request_id: String,
    pub item_id: String,
    pub expected_version: u64,
    pub confirm_stop: bool,
    pub expected_execution_id: Option<String>,
    pub held_queue: Option<super::super::types::HeldQueueChoice>,
}

/// 插队停止前在**同一份新鲜视图**上核验过的官方队列身份（仅内部传递）。
///
/// 只记录 `queue.known`、官方队列完整 `inputId` 顺序与已校验处置；**不含**暂停状态
/// （`paused`/`pauseReason` 在停止前后本来就可能变化，不能当作漂移）。停止端口最终
/// 写帧前用它复核一次 `confirm_view`，发送前再用它复核一次停止后的新视图。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PriorityQueueExpectation {
    pub known: bool,
    pub item_ids: Vec<String>,
    pub held: Option<super::super::types::HeldQueueChoice>,
}

impl PriorityQueueExpectation {
    /// 已知非空队列必须同时具备唯一的输入身份和可判定的处置模式。
    pub(crate) fn requires_choice(view: &super::super::types::SessionView) -> Option<bool> {
        // R04（C01）：丢条/重复 ID 的投影不是完整有序队列 → 处置不可判定。
        // `decision_grade()` 已同时覆盖 `known` 与唯一非空 ID，故这里先用它，
        // 再判空集与路由模式。
        if !view.queue.decision_grade() {
            return None;
        }
        if view.queue.items.is_empty() {
            return Some(false);
        }
        match view.input_routing.as_ref()?.mode.as_str() {
            "choice" => Some(true),
            "startNow" | "enqueue" | "guide" => Some(false),
            _ => None,
        }
    }

    /// 本期待值是否要求「处置决定」（捕获时带了 held choice）。
    /// 供把期望值降维成纯数据（跨 crate 注入面）时使用。
    pub(crate) fn required_choice(&self) -> bool {
        self.held.is_some()
    }

    pub(crate) fn capture(
        view: &super::super::types::SessionView,
        held: Option<super::super::types::HeldQueueChoice>,
    ) -> Self {
        Self {
            known: view.queue.known,
            item_ids: view
                .queue
                .items
                .iter()
                .map(|item| item.input_id.clone())
                .collect(),
            held,
        }
    }

    /// 新视图是否仍保持同一官方队列身份与处置资格（不比较暂停状态）。
    pub(crate) fn matches(&self, view: &super::super::types::SessionView) -> bool {
        // 捕获时未知、或复核时未知都不是一致事实；不能把 unknown==unknown
        // 当成可写 CAS 通过。此判断同时覆盖停止前与停止后的最终端口复核。
        if !self.known || !view.queue.known || view.queue.known != self.known {
            return false;
        }
        // R04（C01）：复核时投影丢条/ID 重复 → 这不是「同一份完整有序队列」，
        // 即使条目数恰好相同也不得通过（同一份残缺投影自证一致是本轮要关的洞）。
        if !view.queue.projection_consistent() {
            return false;
        }
        let same_ids = view.queue.items.len() == self.item_ids.len()
            && view
                .queue
                .items
                .iter()
                .map(|item| item.input_id.as_str())
                .eq(self.item_ids.iter().map(String::as_str));
        if !same_ids {
            return false;
        }
        let Some(requires_choice) = Self::requires_choice(view) else {
            return false;
        };
        match &self.held {
            Some(choice) => requires_choice && choice.expected_queue_item_ids == self.item_ids,
            None => !requires_choice,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueueOperationState {
    InFlight,
    Completed,
    Unknown,
    Failed,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueueOperationView {
    pub request_id: String,
    pub state: QueueOperationState,
    pub receipt: Option<super::super::types::ActionReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_failure: Option<StopFailure>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StopFailure {
    pub phase: String,
    pub code: String,
}
pub(crate) struct PriorityClaim {
    pub operation: QueueOperationView,
    pub is_owner: bool,
    pub stop_action_id: String,
    /// 持久发送动作证据；由 store 用来恢复派发，调用方不必读取。
    #[allow(dead_code)]
    pub send_action_id: String,
}

pub(crate) enum PriorityEnd {
    BeforeStop,
    BeforeStopFailure {
        code: String,
    },
    StopBeforeWrite {
        action_id: String,
        generation: u64,
    },
    StopBeforeWriteFailure {
        action_id: String,
        generation: u64,
        code: String,
    },
    StopRejected(super::super::types::ActionReceipt),
}
#[derive(Debug)]
pub(crate) struct PriorityRecovery {
    pub request_id: String,
    pub device_id: String,
    pub session_id: String,
    pub item_id: String,
    pub stop_action_id: String,
    /// 仅用于恢复核对证据，不对手机下发。
    #[allow(dead_code)]
    pub generation: u64,
    #[allow(dead_code)]
    pub execution_id: String,
}

/// **C02：生产入队时对宿主当前权威投影的前序分类。**
///
/// 入队必须与队列项、版本、前序证据在同一条 SQLite 事务里提交；分类只使用
/// 已证实的会话/宿主身份与代际，以及宿主投影里现成的执行/回合 ID
/// （`sourceCommandId` / `foregroundExecutionId` / 终态 `inputId`），
/// **不得**用空闲色、PID 或“看起来没事”推断。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PredecessorEvidence {
    /// 可证的实际前序回合（仍在运行或已有可对位终态）。
    Actual(ExecutionObservation),
    /// 可证没有前序（就绪、当前代际、显式空闲且无遗留终态）；目前仅测试构造。
    #[cfg_attr(not(test), allow(dead_code))]
    None,
    /// 入队时没有权威视图，在领取时以新鲜视图裁决。
    Deferred,
    /// 归属不可信：必须持久阻塞，等待人工核对或后续强证据。
    Unknown { reason: String },
}

impl PredecessorEvidence {
    /// 写入 `zcode_send_queue.predecessor_evidence` 的稳定标记。
    /// 旧账缺列（NULL）= 未知，绝不按成功解释。
    pub(crate) fn marker(&self) -> String {
        match self {
            Self::Actual(observation) => format!("actual:{}", observation.input_id),
            Self::None => "none".to_owned(),
            Self::Deferred => "deferred".to_owned(),
            Self::Unknown { reason } => format!("unknown:{reason}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExecutionObservation {
    pub input_id: String,
    pub execution_id: Option<String>,
    pub terminal: bool,
    pub revision: u64,
    pub generation: u64,
    /// R03 第 7 修轮：终态结果必须穿过服务/store/DB；未终态观察为 None。
    pub result_type: Option<String>,
}
