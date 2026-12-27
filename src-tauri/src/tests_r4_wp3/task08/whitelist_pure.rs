//! Task 08 pure whitelist function tests (references new symbol `project_receipt_reason_code`).
use crate::remote::antigravity_control::dispatch::project_receipt_reason_code;

const ALLOWED: [&str; 15] = [
    "takeover_disabled",
    "config_stale",
    "device_revoked",
    "dev_grant_missing",
    "ticket_stale",
    "cli_unverified",
    "peer_unverified",
    "window_busy",
    "action_pending",
    "permit_busy",
    "record_binding_failed",
    "watermark_failed",
    "ledger_unavailable",
    "spawn_failed",
    "spawn_uncertain",
];

#[test]
fn agy_r4_t08_reason_code_whitelist_accepts_all_fifteen_codes() {
    for code in ALLOWED {
        assert_eq!(
            project_receipt_reason_code(Some(code)).as_deref(),
            Some(code),
            "whitelisted code {code} must pass through unchanged"
        );
    }
}

#[test]
fn agy_r4_t08_reason_code_whitelist_rejects_internal_and_unknown_reasons() {
    for bad in [
        None,
        Some(""),
        Some("manualConfirm"),
        Some("manualNotObserved"),
        Some("awaitingSubmit"),
        Some("attachment:0"),
        Some("attachment:12"),
        Some("weird_custom"),
        Some("recordInvalid"),
        Some("receiptTimeout"),
        Some("restartDispatching"),
        Some("window_busy\n"),
        Some("WINDOW_BUSY"),
    ] {
        assert_eq!(
            project_receipt_reason_code(bad),
            None,
            "non-whitelist reason {bad:?} must not leak as reasonCode"
        );
    }
}
