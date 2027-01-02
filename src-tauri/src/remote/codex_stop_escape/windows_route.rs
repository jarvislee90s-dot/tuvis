//! Windows ordinary Stop is independent of the route used for text. This module
//! contains no dispatcher. A route is a candidate, never authority to act.
use super::StopEscapeChannel;
#[cfg(not(all(windows, feature = "codex-ordinary-native")))]
use super::StopEscapeInfo;
use crate::services::codex_desktop_ipc::{
    adapter::StopIpcFacts, capability::EvidenceSource, reason_code as codes,
};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopTarget {
    pub host_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub channel: StopEscapeChannel,
    pub generation_digest: String,
    pub token: String,
    /// Non-authorizing fingerprint for caller-private recovery reads, safe to
    /// retain across a tab reload. Never accepted as a dispatch token.
    pub read_reference: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StopScope<'a> {
    pub device: &'a str,
    pub host: &'a str,
    pub session: &'a str,
    pub thread: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrozenStop {
    pub device: String,
    pub host: String,
    pub session: String,
    pub thread: String,
    pub turn: String,
    pub generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StopRoute {
    Ipc(FrozenStop),
    WindowsNarrow(FrozenStop),
    Unavailable(String),
}

/// Read facts at most once. No fallback on authorization loss, a mismatched
/// target, or any outcome after a possible write. Narrow observation is lazy.
pub(crate) fn resolve_stop_route(
    scope: StopScope<'_>,
    facts: Result<StopIpcFacts, &'static str>,
    formal_turn: Option<&str>,
    may_have_acted: bool,
    narrow: impl FnOnce() -> Result<(String, String), &'static str>,
) -> StopRoute {
    let denied = |reason: &str| StopRoute::Unavailable(reason.to_owned());
    if may_have_acted {
        return denied("stop_attempt_exists");
    }
    if scope.device.is_empty() {
        return denied("stop_device_unapproved");
    }
    if scope.host.is_empty() {
        return denied("stop_host_unverified");
    }
    if scope.session.is_empty() || scope.session != scope.thread {
        return denied("stop_target_unverified");
    }
    let facts = match facts {
        Ok(f) => f,
        Err(r) => return denied(r),
    };
    let op = &facts.operation;
    // Only explicit transport/capability absence may proceed to observation.
    // Unknown/future policy refusals fail closed, even if transport is down.
    if let Some(code) = op.reason_code.as_deref() {
        if !matches!(
            code,
            codes::OPERATION_TARGET_STALE
                | codes::OPERATION_NO_EVIDENCE
                | codes::OPERATION_NOT_IMPLEMENTED
                | codes::OPERATION_CONTRACT_UNMATCHED
        ) {
            return denied(code);
        }
    } else if !op.allowed {
        return denied("stop_policy_unknown");
    }
    let freeze = |turn: &str, generation: String| FrozenStop {
        device: scope.device.into(),
        host: scope.host.into(),
        session: scope.session.into(),
        thread: scope.thread.into(),
        turn: turn.into(),
        generation,
    };
    if facts.connected && op.implemented && op.evidence != EvidenceSource::None {
        if !op.allowed
            || !facts.fresh
            || facts.connection_epoch == 0
            || facts.owner_epoch != facts.connection_epoch
            || facts.owner_generation == 0
        {
            return denied("stop_target_unverified");
        }
        let Some(turn) = facts
            .active_turn
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        else {
            return denied("no_active_turn");
        };
        if formal_turn != Some(turn) {
            return denied("stop_formal_target_unverified");
        }
        let generation = format!(
            "ipc:{}:{}:{}:{}",
            facts.connection_epoch,
            facts.owner_generation,
            facts.write_generation,
            facts.policy_version
        );
        return StopRoute::Ipc(freeze(turn, generation));
    }
    // Never use a known-stale target to reach a *different* connected route.
    if facts.connected
        && (!facts.fresh
            || facts.connection_epoch == 0
            || facts.active_turn.as_deref() != formal_turn
            || formal_turn.is_none()
            || facts.owner_epoch != facts.connection_epoch
            || facts.owner_generation == 0)
    {
        return denied("stop_target_unverified");
    }
    match narrow() {
        Ok((turn, generation))
            if !turn.trim().is_empty()
                && !generation.is_empty()
                && formal_turn == Some(turn.as_str())
                && (!facts.connected || facts.active_turn.as_deref() == Some(turn.as_str())) =>
        {
            StopRoute::WindowsNarrow(freeze(&turn, generation))
        }
        Ok(_) => denied("stop_target_unverified"),
        Err(r) => denied(r),
    }
}

/// The original route observation (including unavailable transport/policy, for
/// a possible narrow route) cannot be silently rebound after the formal read.
#[cfg(any(test, all(windows, feature = "codex-ordinary-native")))]
pub(crate) fn same_stop_ipc_generation(before: &StopIpcFacts, after: &StopIpcFacts) -> bool {
    before.connected == after.connected
        && before.connection_epoch == after.connection_epoch
        && before.owner_epoch == after.owner_epoch
        && before.owner_generation == after.owner_generation
        && before.fresh == after.fresh
        && before.active_turn == after.active_turn
        && before.operation.implemented == after.operation.implemented
        && before.operation.allowed == after.operation.allowed
        && before.operation.evidence == after.operation.evidence
        && before.operation.reason_code == after.operation.reason_code
        && before.write_generation == after.write_generation
        && before.policy_version == after.policy_version
        && after.write_generation != 0
        && after.policy_version != 0
}

/// Private canonical input to the already-hashed device confirmation ticket.
/// Exclude UI-only hints; binding a missing operation still binds the source,
/// owner and connection generation which established that it was missing.
#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) fn stop_ipc_fingerprint(f: &StopIpcFacts) -> String {
    format!(
        "{:?}",
        (
            (
                f.connected,
                f.connection_epoch,
                f.owner_epoch,
                f.owner_generation
            ),
            (
                f.fresh,
                &f.active_turn,
                f.write_generation,
                f.policy_version
            ),
            (
                f.operation.implemented,
                f.operation.allowed,
                &f.operation.evidence,
                &f.operation.reason_code
            ),
        )
    )
}

#[cfg(not(all(windows, feature = "codex-ordinary-native")))]
impl StopRoute {
    /// T1: no production Stop target/ticket before the shared durable claim
    /// and formal reader are connected. In particular, never advertise a
    /// writable Windows route by mapping a candidate to legacy desktop_ipc().
    pub(crate) fn preview(self) -> StopEscapeInfo {
        let reason = match self {
            Self::Unavailable(reason) => reason,
            Self::Ipc(_) | Self::WindowsNarrow(_) => "stop_claim_unavailable".into(),
        };
        StopEscapeInfo::unavailable(reason, false)
    }
}

#[cfg(test)]
#[path = "windows_route_tests.rs"]
mod tests;
