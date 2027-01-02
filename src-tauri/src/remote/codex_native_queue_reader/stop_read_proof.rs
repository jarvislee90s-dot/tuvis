//! Parent-only, non-replayable post-proof. Binding to the loaded attempt revision
//! and read purpose predates spawning the isolated reader.
use std::time::Instant;

use super::protocol::StopProof;
use super::stop_deadline::StopProofDeadline;
use crate::database::dao::codex_windows_stop_attempt::{
    Attempt, AttemptRef, StopReadPurpose, StopReadRequest,
};

pub(crate) struct FreshStopProof {
    proof: StopProof,
    deadline: StopProofDeadline,
    request: StopReadRequest,
}

impl FreshStopProof {
    /// Only the real supervisor creates this value on successful, bounded read.
    pub(super) fn from_reader(
        proof: StopProof,
        deadline: StopProofDeadline,
        request: StopReadRequest,
    ) -> Self {
        Self {
            proof,
            deadline,
            request,
        }
    }

    /// Evidence in the integration fixture is synthetic and never available in product builds.
    #[cfg(test)]
    pub(crate) fn test_sample(
        proof: StopProof,
        sampled_at: Instant,
        request: StopReadRequest,
    ) -> Self {
        Self::test_sample_before(
            proof,
            sampled_at,
            sampled_at
                + std::time::Duration::from_millis(super::stop_deadline::STOP_PROOF_BUDGET_MS),
            request,
        )
    }

    #[cfg(test)]
    pub(crate) fn test_sample_before(
        proof: StopProof,
        started: Instant,
        caller_deadline: Instant,
        request: StopReadRequest,
    ) -> Self {
        Self::from_reader(
            proof,
            StopProofDeadline::new(started, caller_deadline),
            request,
        )
    }

    pub fn proof(&self) -> &StopProof {
        &self.proof
    }
    pub fn expires_at(&self) -> Instant {
        self.deadline.expires_at()
    }
    pub fn bound_to_hold(&self, attempt: &Attempt) -> bool {
        self.request.bound_to_hold(attempt)
    }
    pub fn matches(&self, key: &AttemptRef, purpose: StopReadPurpose) -> bool {
        self.request.matches(key, purpose)
    }
}
