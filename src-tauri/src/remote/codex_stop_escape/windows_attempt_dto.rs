// Caller-scoped view of a persisted Windows ordinary Stop attempt.
use super::StopEscapeChannel;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopAttemptDto {
    pub host_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub attempt_id: String,
    pub revision: i64,
    pub channel: StopEscapeChannel,
    pub phase: &'static str,
    pub dispatch_done: bool,
    pub reason_code: String,
    pub can_reconcile: bool,
    pub can_resume: bool,
}
