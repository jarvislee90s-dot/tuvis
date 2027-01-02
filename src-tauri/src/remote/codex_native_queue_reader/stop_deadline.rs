//! One monotonic deadline shared by reading and committing its proof.
use std::time::{Duration, Instant};

use super::protocol::StopPreProof;

pub(super) const STOP_PROOF_BUDGET_MS: u64 = 3500;

/// Never replenish the caller's remaining budget on reader return or while
/// waiting to acquire the stop/DeviceStore/SQLite gates.
#[derive(Debug, Clone, Copy)]
pub(super) struct StopProofDeadline(Instant);
impl StopProofDeadline {
    pub(super) fn new(started: Instant, caller_deadline: Instant) -> Self {
        Self(
            caller_deadline.min(
                started
                    .checked_add(Duration::from_millis(STOP_PROOF_BUDGET_MS))
                    .unwrap_or(started),
            ),
        )
    }
    pub(super) fn expires_at(self) -> Instant {
        self.0
    }
}

/// Newly captured pre-proof, qualified by this process supervisor. Not Clone or
/// Deserialize: a claim consumes it once, carrying the original absolute budget.
#[derive(Debug)]
pub struct FreshStopPreProof {
    proof: StopPreProof,
    deadline: StopProofDeadline,
}
impl FreshStopPreProof {
    pub(super) fn from_reader(proof: StopPreProof, deadline: StopProofDeadline) -> Self {
        Self { proof, deadline }
    }
    #[cfg(all(test, windows, feature = "codex-ordinary-native"))]
    pub(crate) fn test_sample_before(
        proof: StopPreProof,
        started: Instant,
        caller_deadline: Instant,
    ) -> Self {
        Self::from_reader(proof, StopProofDeadline::new(started, caller_deadline))
    }
    pub fn proof(&self) -> &StopPreProof {
        &self.proof
    }
    pub fn expires_at(&self) -> Instant {
        self.deadline.expires_at()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stop239_deadline_only_shortens() {
        let now = Instant::now();
        for ms in [0, 1, 100, 3500, 4000, 30000] {
            let caller = now + Duration::from_millis(ms);
            assert_eq!(
                StopProofDeadline::new(now, caller).expires_at(),
                now + Duration::from_millis(ms.min(STOP_PROOF_BUDGET_MS)),
            );
        }
        let expired = now - Duration::from_millis(1);
        assert_eq!(StopProofDeadline::new(now, expired).expires_at(), expired);
    }
}
