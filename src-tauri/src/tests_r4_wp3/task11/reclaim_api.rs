//! Task 11 `ClientReclaim` + `DeliveryGuard::close_and_wait` type/signature contract tests.
use crate::services::antigravity_control::transport::{ClientReclaim, DeliveryGuard};
use std::time::{Duration, Instant};

#[test]
fn agy_r4_t11_client_reclaim_enum_variants_exist_with_instant_payload() {
    let now = Instant::now();
    let natural = ClientReclaim::NaturalExit(now);
    let term = ClientReclaim::Terminated(now + Duration::from_millis(50));
    let pending = ClientReclaim::Pending;

    assert!(matches!(natural, ClientReclaim::NaturalExit(_)));
    assert!(matches!(term, ClientReclaim::Terminated(_)));
    assert!(matches!(pending, ClientReclaim::Pending));
    match natural {
        ClientReclaim::NaturalExit(at) => assert_eq!(at, now),
        _ => unreachable!(),
    }
}

#[test]
fn agy_r4_t11_delivery_guard_exposes_close_and_wait_returning_client_reclaim() {
    // Compile-time signature lock (no real process spawned):
    // `fn close_and_wait(self, budget: Duration) -> ClientReclaim` (consumes guard by value).
    let method: fn(DeliveryGuard, Duration) -> ClientReclaim = DeliveryGuard::close_and_wait;
    // Also prove call syntax compiles on an owned DeliveryGuard value type via a typed closure.
    let _caller =
        |g: DeliveryGuard, budget: Duration| -> ClientReclaim { g.close_and_wait(budget) };
    let _ = method;
}
