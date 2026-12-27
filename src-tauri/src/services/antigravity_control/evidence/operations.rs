//! 只归并调用方本次已核实的证据。不签票、不读取上一次的状态，也不从诊断推导授权。
use super::Operation;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SendState {
    Unpaired,
    TakeoverDisabled,
    ConfigIncomplete,
    WindowUnverified,
    BodyOnly,
    DeviceUnauthorized,
    ActionPending,
    WindowBusy,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    Explain,
    Issue,
    Register,
    Effect,
}

/// 操作对象和票据必须已由相应入口逐项验证。普通发送的忙闲不适用于决定类操作。
pub(crate) struct TargetFacts {
    pub paired: bool,
    pub enabled: bool,
    pub config_error: Option<&'static str>,
    pub target_error: Option<&'static str>,
    pub channel: bool,
    pub authorized: bool,
    pub pending: bool,
    pub busy: Option<&'static str>,
    pub ticket: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OperationDecision {
    pub availability: &'static str,
    pub reason_code: &'static str,
    pub recovery: &'static str,
    pub generation_ref: String,
    #[serde(skip)]
    pub state: SendState,
}

impl OperationDecision {
    pub fn ready(&self) -> bool {
        self.state == SendState::Ready && self.availability == "ready"
    }
}

pub(crate) fn evaluate(
    facts: &TargetFacts,
    op: Operation,
    purpose: Purpose,
    generation: &str,
) -> OperationDecision {
    use SendState::*;
    let (state, availability, reason_code, recovery) = if !facts.paired {
        (Unpaired, "blocked", "device_revoked", "authorize")
    } else if !facts.enabled {
        (TakeoverDisabled, "blocked", "takeover_disabled", "setup")
    } else if let Some(reason) = facts.config_error {
        (ConfigIncomplete, "blocked", reason, "setup")
    } else if let Some(reason) = facts.target_error {
        let availability = if matches!(
            reason,
            "contract_incompatible" | "multiple_owners" | "contract_unknown"
        ) {
            "blocked"
        } else {
            "unknown"
        };
        match reason {
            "window_not_connected" => (WindowUnverified, "blocked", reason, "setup"),
            "launch_unverified" | "magpie_standalone" => {
                (WindowUnverified, "blocked", reason, "original_tool")
            }
            _ => (WindowUnverified, availability, reason, "recheck"),
        }
    } else if !facts.channel {
        (
            BodyOnly,
            "blocked",
            if op == Operation::Send {
                "send_channel_missing"
            } else {
                "provider_missing"
            },
            "original_tool",
        )
    } else if !facts.authorized {
        (
            DeviceUnauthorized,
            "blocked",
            "dev_test_required",
            "authorize",
        )
    } else if op == Operation::Send && facts.pending {
        (
            ActionPending,
            "needs_check",
            "action_pending",
            "verify_action",
        )
    } else if let Some(reason) = facts.busy.filter(|_| op == Operation::Send) {
        (WindowBusy, "blocked", reason, "wait")
    } else if purpose == Purpose::Explain {
        (WindowUnverified, "needs_check", "check_required", "recheck")
    } else if !facts.ticket && purpose != Purpose::Issue {
        (WindowUnverified, "unknown", "ticket_stale", "recheck")
    } else {
        (Ready, "ready", "ready", "none")
    };
    OperationDecision {
        state,
        availability,
        reason_code,
        recovery,
        generation_ref: generation.into(),
    }
}
